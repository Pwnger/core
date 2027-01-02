//! §9: the send queue. A letter stays with us until the other side confirms receipt; without a confirmation it is encrypted
//! anew at growing intervals. All the state is in the database.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use msgr_net::net::Onion;
use msgr_net::store::{RecordId, Token, record_id};

use crate::attachments::MAX_SEARCH_MS;
use crate::client::{Client, ClientError, Event, Live, Result, Unwanted, now_ms, today};
use crate::content::{
    Body, Content, GROUP, MAX_ACKS, PLACE, PROFILE, QUEUE, ROSTER, STORY, TIMER, WATCHED,
};
use crate::db::Tx;
use crate::envelope::{Queue, new_salt};
use crate::files::SMALL;
use crate::invite::Invite;
use crate::model::{self as m, Contact, Download, Group, Message, Outgoing, Payload, Upload};
use crate::network::REFUSED;
use crate::{attachments, cards, groups, offline, places};

const RETRY_MS: u64 = 600_000;
/// Letters with receipts that wait for one contact.
const MAX_RECEIPTS: usize = 8;
/// The same for people nearby. Nobody tells whether they have taken one there, so the oldest gives way.
const MAX_NEARBY: usize = 100;
const SOON_MS: u64 = 60_000;
const MAX_RETRY_MS: u64 = 12 * 3_600_000;
const DAY_MS: u64 = 86_400_000;
pub(crate) const GIVE_UP_MS: u64 = 14 * DAY_MS;
/// Confirmations that have not left within a week are of no use to anyone.
const KEEP_ONCE_MS: u64 = 7 * DAY_MS;
/// For this many days after an exchange without the internet we consider that the other side may not be going online at all.
pub(crate) const NEAR_DAYS: u32 = 14;
/// This long we wait for the poller to confirm the envelope given. A repeat is harmless: the envelope is the same.
pub(crate) const HELD: Duration = Duration::from_secs(20);

/// A queue record in memory. The truth is in the database.
pub(crate) struct Meta {
    pub contact: u32,
    pub chat: u32,
    pub next_ms: u64,
    pub placed: bool,
    /// That it is placed is not on the disk yet, nor that its file has to follow: until then it counts as unsent.
    pub settling: bool,
    /// It lies in a mailbox of ours.
    pub ours: bool,
    pub message: Option<u64>,
    pub handshake: bool,
    /// What the other side is waiting for ahead of the letters themselves.
    pub urgent: bool,
    /// Only a receipt.
    pub once: bool,
    /// Until this time we carry the record ourselves or wait before trying again.
    pub busy: Option<Instant>,
    /// We are carrying it right now.
    pub calling: bool,
    /// Until this time the record is given out to a poll.
    pub held: Option<Instant>,
    /// The envelope given in answer to a poll: the confirmation will come for it.
    pub given: Option<RecordId>,
}

impl Meta {
    pub fn of(item: &Outgoing) -> Self {
        Self {
            contact: item.contact,
            chat: item.chat,
            next_ms: item.next_ms,
            placed: item.tries > 0,
            settling: false,
            ours: item.ours,
            message: item.message,
            handshake: matches!(item.payload, Payload::Handshake { .. }),
            urgent: urgent(item),
            once: item.once,
            busy: None,
            calling: false,
            held: None,
            given: None,
        }
    }

    /// It has not left yet and its time has come. The news that a story has been seen waits for its time: called at once, the
    /// mailbox of the author would see who has watched.
    pub fn fresh(&self) -> bool {
        !self.placed && self.next_ms <= now_ms()
    }

    pub fn calling(&self) -> bool {
        self.calling
    }

    /// Those who were carrying it are no more.
    pub fn release(&mut self) {
        (self.busy, self.calling, self.held) = (None, false, None);
    }

    /// How much longer this record is busy. A stranger who came for it does not wait for our call. And whoever comes themselves
    /// does not wait until we try again: only our call may be refused or fail.
    fn hold(&self, taker: Taker) -> Duration {
        let left = |until: Option<Instant>| {
            until.map_or(Duration::ZERO, |t| t.saturating_duration_since(Instant::now()))
        };
        let busy = match taker {
            Taker::Call => true,
            Taker::Poll => self.calling,
            Taker::Carrier => false,
        };
        left(self.held).max(if busy { left(self.busy) } else { Duration::ZERO })
    }
}

/// The queue records for this contact. Memory knows about every record in the database, and there is no need to read the whole
/// queue for a few: a long letter to a big group is hundreds of records.
pub(crate) fn of(client: &Client, t: &Tx<'_>, contact: u32) -> Result<Vec<(u64, Outgoing)>> {
    let ours: Vec<u64> = {
        let live = client.live();
        live.outbox.iter().filter(|(_, i)| i.contact == contact).map(|(seq, _)| *seq).collect()
    };
    let read = |seq| Ok(t.get::<Outgoing>(&m::out_item(seq))?.map(|item| (seq, item)));
    ours.into_iter().filter_map(|seq| read(seq).transpose()).collect()
}

/// These take the place of one that was sealed at `sealed_ms` and may have left: if they are deleted now, the other side has
/// to be told.
pub(crate) fn heard(
    client: &Client,
    t: &mut Tx<'_>,
    contact: u32,
    sealed_ms: u64,
    these: impl Fn(&Outgoing) -> bool,
) -> Result<()> {
    for (key, item) in of(client, t, contact)?.into_iter().filter(|(_, i)| these(i)) {
        t.put(&m::out_item(key), &Outgoing { sealed_ms, ..item })?;
    }
    Ok(())
}

/// How many letters are due to be sent to the contact and how soon the next one will be due.
pub(crate) fn waiting(client: &Client, contact: u32) -> (usize, Option<Duration>) {
    let alone = client.alone();
    let live = client.live();
    let now = now_ms();
    let ours = live.outbox.values().filter(|i| i.contact == contact);
    let acks = live.acks.contains(&contact);
    // Those who carry our requests would see whose letter they have just brought.
    let hushed = Client::hushed(&live, contact).filter(|_| alone);
    let mut due = usize::from(acks && hushed.is_none());
    let mut next = hushed.filter(|_| acks);
    for i in ours {
        let left = Duration::from_millis(i.next_ms.saturating_sub(now)).max(i.hold(Taker::Call));
        // A bundle has just named it to whoever takes the file, and to nobody else.
        let left = left.max(hushed.filter(|_| i.once).unwrap_or_default());
        if left.is_zero() {
            due += 1;
        } else {
            next = Some(next.map_or(left, |n: Duration| n.min(left)));
        }
    }
    (due, next)
}

/// Whether something is still to go to the contact. A receipt kept only for people nearby does not count.
pub(crate) fn expects(live: &Live, contact: u32) -> bool {
    let goes = |i: &Meta| i.placed && i.next_ms != u64::MAX || i.fresh();
    live.outbox.values().any(|i| i.contact == contact && goes(i))
}

/// Together with the contact again: what is unconfirmed may have stayed in a mailbox they will not look into any more. We wait
/// a minute in case they still take it themselves, then give it directly. What waited only for our next try goes now. Until they
/// know us (`knows`), that is only the handshake.
pub(crate) fn together(live: &mut Live, contact: u32, knows: bool) {
    let soon = now_ms() + SOON_MS;
    let goes =
        |i: &&mut Meta| i.contact == contact && i.next_ms != u64::MAX && (knows || i.handshake);
    for i in live.outbox.values_mut().filter(goes) {
        i.next_ms = i.next_ms.min(soon);
        // Given to a poll just before we parted, it was lost together with the connection.
        (i.busy, i.held) = (i.busy.filter(|_| i.calling), None);
    }
}

/// Our own mailbox has started anew, and all it held is gone: what we had left there goes again.
pub(crate) fn lost_there(client: &Client) {
    let now = now_ms();
    for i in client.live().outbox.values_mut().filter(|i| i.ours) {
        if i.next_ms != u64::MAX {
            i.next_ms = i.next_ms.min(now);
        }
    }
}

/// The same on the disk. The new start is remembered there, so nobody would tell us once more after the program is closed.
pub(crate) fn lost_for_good(t: &mut Tx<'_>) -> Result<()> {
    let now = now_ms();
    for (key, i) in t.scan::<Outgoing>(&m::outbox())? {
        if i.ours && i.next_ms != u64::MAX && i.next_ms > now {
            t.put(&key, &Outgoing { next_ms: now, ..i })?;
        }
    }
    // shortcut: a former mailbox that starts anew brings back what lies in the present one too, until it matters.
    attachments::lost(t)
}

/// They are here: the mailbox this letter has just gone to is not the one they will look into.
pub(crate) fn soon(live: &mut Live, seq: u64) {
    if let Some(i) = live.outbox.get_mut(&seq).filter(|i| i.next_ms != u64::MAX) {
        i.next_ms = i.next_ms.min(now_ms() + SOON_MS);
    }
}

/// What we have put off is tried at once.
pub(crate) fn again(live: &mut Live) {
    for i in live.outbox.values_mut() {
        i.busy = i.busy.filter(|_| i.calling);
    }
}

/// Who takes a letter.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Taker {
    /// We ourselves, to deliver it. Handshake steps leave only this way too.
    Call,
    /// The other side came for it.
    Poll,
    /// A stranger came for it: the other side has no connection of their own. Meanwhile we are most likely calling them in
    /// vain, so what is busy with that call is given out too: the envelope is one and the same.
    Carrier,
}

/// Takes the next letter for the contact and occupies it for `hold`.
pub(crate) fn choose(client: &Client, contact: u32, hold: Duration, taker: Taker) -> Option<u64> {
    let alone = client.alone();
    let hushed = |live: &Live| alone && Client::hushed(live, contact).is_some();
    let acks = {
        let mut live = client.live();
        room(&live, contact) && !hushed(&live) && live.acks.remove(&contact)
    };
    if acks {
        // It did not work: the confirmations stayed in the database and will come back with the next message.
        let _ = queue_receipt(client, contact);
    }
    let now = now_ms();
    let mut live = client.live();
    let quiet = hushed(&live);
    let ours = |i: &Meta| {
        i.contact == contact && (taker == Taker::Call || !i.handshake) && !(i.once && quiet)
    };
    let free = |i: &Meta| i.next_ms <= now && i.hold(taker).is_zero();
    let due = live.outbox.iter().filter(|(_, i)| ours(i) && free(i));
    // The urgent alternates with letters: through people nearby one arrives per round, and a stream of confirmations would not
    // let a letter through at all. New is more important than repeats.
    let turn = live.peers.get(&contact).is_some_and(|p| p.urgent);
    let order = |(seq, i): &(&u64, &Meta)| (i.urgent == turn, i.placed, i.next_ms, **seq);
    let (seq, urgent) = due.min_by_key(order).map(|(seq, i)| (*seq, i.urgent))?;
    live.peer(contact).urgent = urgent;
    let (meta, until) = (live.outbox.get_mut(&seq)?, Some(Instant::now() + hold));
    match taker {
        Taker::Call => (meta.busy, meta.calling) = (until, true),
        Taker::Poll | Taker::Carrier => meta.held = until,
    }
    Some(seq)
}

/// Whether one more receipt is of use. Those that wait do not get through: what has come since waits for the next one.
pub(crate) fn room(live: &Live, contact: u32) -> bool {
    let waits = |i: &&Meta| i.contact == contact && i.once && i.next_ms != u64::MAX;
    live.outbox.values().filter(waits).count() < MAX_RECEIPTS
}

pub(crate) fn queue_receipt(client: &Client, contact: u32) -> Result<()> {
    let gone = client.db.write(|t| {
        let mut gone = Vec::new();
        let Some(mut c) = Contact::load(t, contact)? else { return Ok(gone) };
        let ids: Vec<_> = c.acks.drain(..c.acks.len().min(MAX_ACKS)).collect();
        if ids.is_empty() {
            return Ok(gone);
        }
        if !c.acks.is_empty() {
            client.live().acks.insert(contact);
        }
        c.save(t)?;
        let (id, now) = (msgr_net::crypto::random()?, now_ms());
        let raw = Content { id, time_ms: now, body: Body::Received(ids) }.encode()?;
        let mut item = Outgoing::new(contact, Payload::Content { id, raw }, now);
        item.once = true;
        client.add_item(t, &item)?;
        let mut all: Vec<u64> = {
            let live = client.live();
            let ours = live.outbox.iter().filter(|(_, i)| i.contact == contact && i.once);
            ours.map(|(seq, _)| *seq).collect()
        };
        all.sort_unstable();
        all.truncate(all.len().saturating_sub(MAX_NEARBY));
        for seq in all {
            t.del(&m::out_item(seq))?;
            gone.push(seq);
        }
        Ok::<_, ClientError>(gone)
    })?;
    client.live().outbox.retain(|seq, _| !gone.contains(seq));
    Ok(())
}

/// What the other side is waiting for ahead of the messages themselves.
pub(crate) fn urgent(item: &Outgoing) -> bool {
    let news = |raw: &[u8]| matches!(raw.first(), Some(&(QUEUE | PLACE)));
    item.once || matches!(&item.payload, Payload::Content { raw, .. } if news(raw))
}

/// The record's envelope and the queue it goes into. A new one is saved together with the ratchet state.
pub(crate) fn seal(t: &mut Tx<'_>, seq: u64) -> Result<Option<(Outgoing, Queue)>> {
    let Some(mut item) = t.get::<Outgoing>(&m::out_item(seq))? else { return Ok(None) };
    // A full disk has not let it go yet, and after weeks it must not arrive.
    if late(&item, now_ms()) {
        return Err(ClientError::NotFound);
    }
    let Some(mut contact) = Contact::load(t, item.contact)? else { return Ok(None) };
    let Some(to) = item.to.clone().or_else(|| contact.send.clone()) else {
        return Err(ClientError::NotFound);
    };
    // After a return from a copy the leader looks through the list first: whoever was removed since then is in it again.
    let unsure = |g: Group| g.unsure && kind(&item) == Some(GROUP);
    if item.chat != item.contact && t.get::<Group>(&m::group(item.chat))?.is_some_and(unsure) {
        return Err(ClientError::NotFound);
    }
    if item.envelope.is_none() {
        let salt = new_salt()?;
        let plain = match &item.payload {
            Payload::Handshake { plain } => plain.clone(),
            Payload::Content { raw, .. } => {
                let ratchet = contact.ratchet.as_mut().filter(|r| r.can_send());
                let plain = ratchet.ok_or(ClientError::NotFound)?.encrypt(raw, &salt)?;
                contact.save(t)?;
                plain
            }
        };
        item.envelope = Some(to.seal(plain, &salt)?);
        item.sealed_ms = now_ms();
        item.relay = None;
        t.put(&m::out_item(seq), &item)?;
    }
    Ok(Some((item, to)))
}

/// The same, for sending. `None` — nothing to send or nothing to send it with yet: the record is removed or put off.
pub(crate) fn ready(client: &Client, contact: u32, seq: u64) -> Option<(Outgoing, Queue)> {
    let sealed = client.db.write(|t| {
        // Not after the transaction: a session that has begun by then has already set the letter free.
        let sealed = seal(t, seq).inspect_err(|_| postpone(client, seq, MAX_PAUSE))?;
        // There is no record: it was removed or a disk failure cancelled it. While the transaction runs nobody will get this
        // number, and afterwards we would be throwing away a new letter.
        if sealed.is_none() {
            client.live().outbox.remove(&seq);
        }
        // The transaction that added ours was rolled back, and the number is already somebody else's.
        Ok::<_, ClientError>(sealed.filter(|(item, _)| item.contact == contact))
    });
    sealed.unwrap_or_else(|e| {
        if !matches!(e, ClientError::NotFound) {
            postpone(client, seq, MAX_PAUSE);
        }
        None
    })
}

const MAX_PAUSE: Duration = Duration::from_secs(60);

/// The envelope `sent` was refused. If a new session has begun meanwhile, that says nothing about the new
/// queue, and the letter need not wait. In a transaction: the session must not change between the two steps.
/// The same if the letter was released while the answer was on its way: it had overtaken the last step of the
/// handshake, and the contact knows us by now.
pub(crate) fn reject(client: &Client, seq: u64, sent: &RecordId, pause: Duration) -> Duration {
    let checked = client.db.write(|t| {
        let item = t.get::<Outgoing>(&m::out_item(seq))?;
        let same = item.and_then(|i| i.envelope).is_some_and(|e| record_id(&e) == *sent);
        let mut live = client.live();
        let Some(meta) = live.outbox.get_mut(&seq) else { return Ok(Duration::ZERO) };
        let pause = if same && meta.calling { pause } else { Duration::ZERO };
        (meta.busy, meta.calling) = (Some(Instant::now() + pause), false);
        Ok::<_, ClientError>(pause)
    });
    checked.unwrap_or_else(|_| {
        postpone(client, seq, pause);
        pause
    })
}

/// A letter in answer to a contact's poll.
pub(crate) fn hand(client: &Client, contact: u32, taker: Taker) -> Option<Vec<u8>> {
    while let Some(seq) = choose(client, contact, HELD, taker) {
        let Some(envelope) = ready(client, contact, seq).and_then(|(item, _)| item.envelope) else {
            continue;
        };
        if let Some(meta) = client.live().outbox.get_mut(&seq) {
            meta.given = Some(record_id(&envelope));
        }
        return Some(envelope);
    }
    None
}

/// The step of a handshake that follows `after` in the queue known as `name.1` at `name.0`: two handshakes
/// may go on with one contact. Changes nothing: two people may have come by one link.
pub(crate) fn step(
    client: &Client,
    contact: u32,
    name: (&Onion, &Token),
    after: &RecordId,
) -> Option<Vec<u8>> {
    let steps: Vec<u64> = {
        let live = client.live();
        let ours = live.outbox.iter().filter(|(_, i)| i.contact == contact && i.handshake);
        ours.map(|(seq, _)| *seq).collect()
    };
    let envelope = |seq| {
        let (item, queue) = ready(client, contact, seq)?;
        item.envelope.filter(|_| queue.token(name.0).is_ok_and(|tok| tok == *name.1))
    };
    let mut all: Vec<_> = steps.into_iter().filter_map(envelope).collect();
    let at = all.iter().position(|e| record_id(e) == *after).map_or(0, |at| at + 1);
    (at < all.len()).then(|| all.swap_remove(at))
}

/// The poller got this envelope, and those given before did not reach them: they can be given again.
pub(crate) fn taken(client: &Client, contact: u32, id: &RecordId) {
    let (mut seq, mut again) = (None, None);
    {
        let mut live = client.live();
        for (at, i) in live.outbox.iter_mut().filter(|(_, i)| i.contact == contact) {
            match i.given {
                Some(given) if given == *id => seq = Some(*at),
                Some(_) => {
                    (i.given, i.held) = (None, None);
                    again = Some(i.urgent);
                }
                None => {}
            }
        }
        // A repeat of the same poll gets the same: the answer to the first may not have arrived yet.
        if let Some(urgent) = again {
            live.peer(contact).urgent = !urgent;
        }
    }
    if let Some(seq) = seq
        && finish(client, seq, *id, At::Person).is_err()
        && let Some(meta) = client.live().outbox.get_mut(&seq)
    {
        // The disk does not take it: given again at once, the letter would go round and round. Nor is it set free by the
        // receipt for another one.
        (meta.given, meta.held) = (None, Some(Instant::now() + REFUSED));
    }
}

/// Who has taken an envelope.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum At {
    Person,
    Theirs,
    Ours,
    /// Ours, though they usually look only into theirs, which is silent now, or into another of ours. `true` — the present
    /// one, and they know a former one.
    Spare(bool),
}

/// The envelope `sent` was accepted.
pub(crate) fn finish(client: &Client, seq: u64, sent: RecordId, at: At) -> Result<()> {
    // Without a service of our own nobody can come to us for the pieces.
    let home = client.book().is_ok_and(|book| book.direct);
    let push = at != At::Person || client.alone() || !home;
    let mut former = None;
    let item = client.db.write(|t| {
        let (item, counted) = record(t, seq, sent, at, push)?;
        // Before anybody else writes: news that they have moved may come this very moment, and then the letter must go
        // again now, not in twelve hours.
        if let (Some(item), Some(meta)) =
            (item.as_ref().filter(|_| counted), client.live().outbox.get_mut(&seq))
        {
            former = Some(meta.placed);
            *meta = Meta { settling: true, ..Meta::of(item) };
        }
        Ok::<_, ClientError>(item)
    });
    if let Some(meta) = client.live().outbox.get_mut(&seq) {
        meta.settling = false;
        if item.is_err() {
            // Nothing was written.
            (meta.placed, meta.next_ms) = (former.unwrap_or(meta.placed), 0);
        }
    }
    let item = item?;
    if item.is_none() {
        client.live().outbox.remove(&seq);
    }
    if let Some(item) = item.filter(|i| i.message.is_some()) {
        client.emit(Event::Messages(item.chat));
        client.emit(Event::Status);
    }
    if push {
        // The chunks of the file will follow the letter.
        client.wake.notify_waiters();
    }
    Ok(())
}

/// Accounts for an accepted envelope. `None` — the record is not needed any more.
/// `push` — they will not come to us for the file of this letter, we carry the chunks ourselves. `false` — it is another
/// envelope by now, and whoever carries it goes on.
/// whoever carries it goes on.
fn record(
    t: &mut Tx<'_>,
    seq: u64,
    sent: RecordId,
    at: At,
    push: bool,
) -> Result<(Option<Outgoing>, bool)> {
    // While the copy was in flight, a confirmation could have come, and the record is already removed.
    let Some(mut item) = t.get::<Outgoing>(&m::out_item(seq))? else { return Ok((None, true)) };
    // Or the queue has changed, and the envelope that left is addressed to the previous one: it does not count.
    if item.envelope.as_deref().map(record_id) != Some(sent) {
        return Ok((Some(item), false));
    }
    let now = now_ms();
    // In a spare one a receipt may never be seen: it goes on like a letter.
    if item.once && !matches!(at, At::Spare(_)) {
        let near = |c: &Contact| c.near_day + NEAR_DAYS >= today();
        if !Contact::load(t, item.contact)?.is_some_and(|c| near(&c)) {
            t.del(&m::out_item(seq))?;
            return Ok((None, true));
        }
        // It does not go into the network any more, but still gets into a file and to a neighbor until the time runs out.
        item.next_ms = u64::MAX;
        t.put(&m::out_item(seq), &item)?;
        return Ok((Some(item), true));
    }
    let first = item.tries == 0;
    // A letter will not go anywhere from a mailbox while it works: a repeat is needed only if it is restarted. In a spare one
    // they may not look at all: when theirs answers again, it has to go there.
    let stored = matches!(at, At::Theirs | At::Ours);
    let retry = if stored { MAX_RETRY_MS } else { RETRY_MS << item.tries.min(10) };
    item.next_ms = now + retry.min(MAX_RETRY_MS);
    item.tries += 1;
    item.ours = matches!(at, At::Ours | At::Spare(_));
    if matches!(item.payload, Payload::Content { .. }) {
        (item.envelope, item.relay) = (None, None);
    }
    if item.message.is_some() || item.upload.is_some() {
        let mut upload = match item.upload.filter(|_| push) {
            // A big file waits for its reader at home: a mailbox has no room for it.
            Some(id) => t.get::<Upload>(&m::upload(id))?.filter(|u| u.size as usize <= SMALL),
            None => None,
        };
        if let Some(u) = &mut upload {
            u.left = (0..attachments::count(u.size)).collect();
            u.round += 1;
            u.home = matches!(at, At::Ours | At::Spare(_));
            u.turn = matches!(at, At::Spare(true)).into();
            u.owes |= first && item.message.is_some();
            (u.next_ms, u.tries) = (0, 0);
            t.put(&m::upload(u.id), u)?;
        }
        // The photo of a profile has no letter in a chat.
        if let Some(message) = item.message.filter(|_| first) {
            set_status(t, item.chat, message, |msg| {
                msg.unplaced = msg.unplaced.saturating_sub(1) + u16::from(upload.is_some());
            })?;
        }
    }
    t.put(&m::out_item(seq), &item)?;
    Ok((Some(item), true))
}

fn late(o: &Outgoing, now: u64) -> bool {
    let keep = match kind(o) {
        _ if o.once => KEEP_ONCE_MS,
        // The story itself is over by then.
        Some(STORY | WATCHED) => DAY_MS,
        _ => GIVE_UP_MS,
    };
    now.saturating_sub(o.created_ms) > keep
}

/// Removes records whose time has run out, even if there was no network all that time.
pub(crate) fn expire(client: &Client) -> Result<()> {
    let now = now_ms();
    let ahead = |at: u64| at != u64::MAX && at > now + MAX_RETRY_MS;
    let gone = client.db.write(|t| {
        let mut gone = Vec::new();
        // The clock was ahead and has been put right: without this the letter would wait, and be kept, for as long as it was
        // wrong.
        for (key, mut item) in t.scan::<Outgoing>(&m::outbox())? {
            if item.created_ms > now + DAY_MS || ahead(item.next_ms) {
                item.created_ms = item.created_ms.min(now);
                item.next_ms = if ahead(item.next_ms) { 0 } else { item.next_ms };
                t.put(&key, &item)?;
                if let Some(meta) = client.live().outbox.get_mut(&m::seq_of(&key)) {
                    meta.next_ms = item.next_ms;
                }
            }
        }
        for (key, mut d) in t.scan::<Download>(&m::downloads())? {
            // A story looked for in vain stays put.
            let ahead = d.next_ms != u64::MAX && d.next_ms > now + MAX_SEARCH_MS;
            if d.created_ms > now + DAY_MS || ahead {
                d.created_ms = d.created_ms.min(now);
                d.next_ms = if ahead { 0 } else { d.next_ms };
                t.put(&key, &d)?;
            }
        }
        // The parts of one letter to one person expire together: they missed one letter.
        let mut missed = HashSet::new();
        for (key, item) in
            t.scan::<Outgoing>(&m::outbox())?.into_iter().filter(|(_, o)| late(o, now))
        {
            if let Some(message) = item.message
                && missed.insert((message, item.contact))
            {
                set_status(t, item.chat, message, |msg| msg.missed = msg.missed.saturating_add(1))?;
            }
            take_back(t, &item)?;
            erase(Some(client), t, &key, &item)?;
            groups::ask_on(client, t, &item)?;
            gone.push((m::seq_of(&key), item.chat));
        }
        Ok::<_, ClientError>(gone)
    })?;
    for (seq, chat) in gone {
        client.live().outbox.remove(&seq);
        client.emit(Event::Messages(chat));
    }
    Ok(())
}

/// Removes a record together with its file transfer and writes it off the letter's counters.
/// `client` is absent while the database is being opened: nothing is on its way yet.
fn erase(client: Option<&Client>, t: &mut Tx<'_>, key: &[u8], item: &Outgoing) -> Result<()> {
    t.del(key)?;
    let mut owes = item.tries == 0;
    if let Some(id) = item.upload
        && let Some(u) = t.get::<Upload>(&m::upload(id))?
    {
        owes |= u.owes;
        if let Some(client) = client.filter(|_| u.round > 0)
            && let Ok(boxes) = attachments::boxes(client, u.contact, true)
        {
            // Nobody will come for its pieces any more. They may lie in a mailbox, or be on the way there. The mailboxes are
            // named now: later the contact may be gone.
            let (key, at) = (u.key.clone(), Instant::now());
            let drops = &mut client.live().drops;
            // Of a deletion that could not be written.
            drops.retain(|f| f.key != key);
            drops.push(Unwanted { boxes, key, at, again: true });
        }
        t.del(&m::upload(id))?;
        if u.round > 1 || u.round > 0 && u.left.len() < attachments::count(u.size).into() {
            attachments::roomier(t, &u)?;
        }
        attachments::settle(t, u.blob)?;
    }
    if let Some(message) = item.message {
        set_status(t, item.chat, message, |msg| {
            // The part could have arrived without the network too.
            msg.unplaced = msg.unplaced.saturating_sub(u16::from(owes));
            msg.unacked = msg.unacked.saturating_sub(1);
        })?;
    }
    Ok(())
}

/// The copies for the people nearby go too: it is not to come any more.
fn take_back(t: &mut Tx<'_>, item: &Outgoing) -> Result<()> {
    let brief = matches!(kind(item), Some(TIMER | STORY | WATCHED | PROFILE));
    // An invitation that comes after the one made in its place would make that one void.
    let invites = groups::introduces_somebody(item);
    if item.message.is_some() || brief || invites || crate::reactions::target_of(item).is_some() {
        for hash in &item.copies {
            offline::drop_copy(t, hash)?;
        }
    }
    Ok(())
}

/// This person will never get this letter.
pub(crate) fn miss(
    client: Option<&Client>,
    t: &mut Tx<'_>,
    key: &[u8],
    item: &Outgoing,
) -> Result<()> {
    if let Some(message) = item.message {
        set_status(t, item.chat, message, |msg| msg.missed = msg.missed.saturating_add(1))?;
    }
    erase(client, t, key, item)
}

/// Letters to a contact that are not needed any more. Returns their numbers, to forget them in memory too when the transaction
/// completes.
pub(crate) fn cancel(
    client: &Client,
    t: &mut Tx<'_>,
    contact: u32,
    what: impl Fn(&Outgoing) -> bool,
) -> Result<Vec<u64>> {
    let (mut gone, mut less) = (Vec::new(), HashSet::new());
    for (seq, item) in of(client, t, contact)?.into_iter().filter(|(_, i)| what(i)) {
        if let Some(message) = item.message
            && less.insert(message)
        {
            set_status(t, item.chat, message, |msg| msg.people = msg.people.saturating_sub(1))?;
        }
        take_back(t, &item)?;
        erase(Some(client), t, &m::out_item(seq), &item)?;
        gone.push(seq);
    }
    Ok(gone)
}

/// The other side does not want the file of letter `id`: to that person the letter has not come.
/// Returns the numbers to forget in memory and the chats to redraw.
pub(crate) fn refused(
    client: &Client,
    t: &mut Tx<'_>,
    contact: u32,
    id: &[u8; 16],
) -> Result<(Vec<u64>, Vec<u32>)> {
    let (mut gone, mut chats) = (Vec::new(), Vec::new());
    for (seq, item) in of(client, t, contact)? {
        let ours = matches!(&item.payload, Payload::Content { id: own, .. } if own == id);
        if ours && item.upload.is_some() && item.message.is_some() {
            miss(Some(client), t, &m::out_item(seq), &item)?;
            gone.push(seq);
            chats.push(item.chat);
        }
    }
    Ok((gone, chats))
}

/// The kind of content, if this is not a handshake.
pub(crate) fn kind(item: &Outgoing) -> Option<u8> {
    match &item.payload {
        Payload::Content { raw, .. } => raw.first().copied(),
        Payload::Handshake { .. } => None,
    }
}

/// Did not leave: we leave this record alone for now.
pub(crate) fn postpone(client: &Client, seq: u64, pause: Duration) {
    // Only in memory: after a restart it is worth trying at once.
    if let Some(meta) = client.live().outbox.get_mut(&seq) {
        (meta.busy, meta.calling) = (Some(Instant::now() + pause), false);
    }
}

pub(crate) fn set_status(
    t: &mut Tx<'_>,
    chat: u32,
    seq: u64,
    f: impl FnOnce(&mut Message),
) -> Result<()> {
    let key = m::message(chat, seq);
    if let Some(mut msg) = t.get::<Message>(&key)? {
        f(&mut msg);
        msg.settle();
        t.put(&key, &msg)?;
    }
    Ok(())
}

/// The other side confirmed receipt: the records are not repeated any more. Returns their numbers and chats, to forget them in
/// memory too when the transaction completes.
pub(crate) fn acknowledged(
    client: &Client,
    t: &mut Tx<'_>,
    contact: u32,
    ids: &[[u8; 16]],
) -> Result<Vec<(u64, u32)>> {
    let (mut gone, mut lists) = (Vec::new(), HashSet::new());
    for (seq, item) in of(client, t, contact)? {
        let Payload::Content { id, raw } = &item.payload else { continue };
        if !ids.contains(id) {
            continue;
        }
        if raw.first() == Some(&QUEUE) {
            places::confirmed(t, contact)?;
        }
        if let Some(number) = places::place_number(raw) {
            // What they confirmed before they knew it has gone to our former mailbox, where we do not look.
            if places::told(t, contact, number)? {
                reseal(client, t, contact)?;
            }
        }
        if let Some(number) = cards::number(raw) {
            cards::told(t, contact, number)?;
        }
        if raw.first() == Some(&ROSTER) {
            lists.insert(item.chat);
        }
        // The file is assembled: there is no point in giving it out or sending the rest of it.
        erase(Some(client), t, &m::out_item(seq), &item)?;
        gone.push((seq, item.chat));
    }
    for group in lists {
        let parts = |i: &Outgoing| i.chat == group && kind(i) == Some(ROSTER);
        if !of(client, t, contact)?.iter().any(|(_, i)| parts(i)) {
            groups::told(t, group, contact)?;
        }
    }
    Ok(gone)
}

/// The requests prepared for neighbours name an address where nobody will be.
pub(crate) fn readdress(client: &Client, t: &mut Tx<'_>, contact: u32) -> Result<()> {
    for (seq, mut item) in of(client, t, contact)? {
        if item.relay.take().is_some() {
            t.put(&m::out_item(seq), &item)?;
        }
    }
    Ok(())
}

/// Everything sealed so far is closed with former keys, in a mailbox too: we seal the letters again and send them now.
pub(crate) fn reseal(client: &Client, t: &mut Tx<'_>, contact: u32) -> Result<()> {
    for (seq, mut item) in of(client, t, contact)? {
        let again = item.tries > 0 && item.next_ms != u64::MAX;
        if item.envelope.is_none() && !again {
            continue;
        }
        (item.envelope, item.relay) = (None, None);
        if again {
            item.next_ms = now_ms();
        }
        t.put(&m::out_item(seq), &item)?;
        if let Some(meta) = client.live().outbox.get_mut(&seq) {
            meta.next_ms = item.next_ms;
            // The mailbox that refused it is not the one it goes to now.
            meta.busy = meta.busy.filter(|_| meta.calling);
        }
    }
    Ok(())
}

/// The handshake has gone further, and its former step need not be repeated. The answer to their return from a copy still
/// has to go: what has moved us on may have been written before they came back.
pub(crate) fn drop_handshake(client: &Client, t: &mut Tx<'_>, c: &Contact) -> Result<Vec<u64>> {
    let back = c.again.iter().any(|a| a.pending.is_some());
    let knock = c.peer.filter(|_| back).map(|p| c.knock(&p)).transpose()?.flatten();
    let knock = knock.map(|s| Invite::queues(&s)).transpose()?.map(|q| q.to_inviter);
    cancel(client, t, c.id, |i| kind(i).is_none() && (knock.is_none() || i.to != knock))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::DbError;
    use crate::model::{Kind, MessageStatus};
    use crate::offline::parse_bundle;
    use crate::testkit::{carry, change, contact, friends, outbox};

    /// Whoever sends without end and takes nothing from us does not fill our database with receipts.
    #[test]
    fn receipts_that_do_not_get_through_have_a_limit() {
        let (_dir, a, _b) = friends("receipts");
        let before = outbox(&a).len();
        for n in 0..5000_u32 {
            let id = [n.to_be_bytes(); 4].concat().try_into().unwrap();
            // The whole contact is written each time.
            if n % 1000 == 0 {
                change(&a, |c| {
                    (0..999).for_each(|k: u32| {
                        c.owe([(n + k + 1).to_be_bytes(); 4].concat().try_into().unwrap())
                    })
                });
            }
            if n % 100 == 0 {
                change(&a, |c| c.owe(id));
                a.live().acks.insert(1);
                choose(&a, 1, HELD, Taker::Call);
            }
        }
        assert_eq!(outbox(&a).len() - before, MAX_RECEIPTS);
        assert!(contact(&a).acks.len() <= 4096 && a.live().acks.contains(&1));
        // Nearby nobody says that they have arrived: there the newest go on, however many have gone before.
        for n in 0..150_u8 {
            a.receipts(false).unwrap();
            change(&a, |c| c.owe([n; 16]));
            a.live().acks.insert(1);
        }
        a.receipts(true).unwrap();
        assert_eq!((outbox(&a).len() - before, contact(&a).acks.len()), (MAX_NEARBY, 0));
        let last = outbox(&a).pop().unwrap().1;
        let Payload::Content { raw, .. } = &last.payload else { panic!() };
        assert!(raw.windows(16).any(|id| *id == [149; 16]));
        assert_eq!(a.live().outbox.len(), outbox(&a).len());
    }

    /// Without our own internet a receipt goes through the hands of those who may just have brought the letter.
    #[test]
    fn a_receipt_waits_before_it_goes_through_people_nearby() {
        let (_dir, a, _b) = friends("quiet-receipt");
        change(&a, |c| c.owe([1; 16]));
        a.errands.set_on(true);
        a.live().acks.insert(1);
        let before = outbox(&a).len();
        let until = Instant::now() + Duration::from_secs(9);
        a.live().hush.insert(1, (until, until));
        a.live().cut = true;
        let (due, next) = waiting(&a, 1);
        assert!(due == 0 && next.is_some_and(|left| left <= Duration::from_secs(9)));
        assert_eq!(choose(&a, 1, HELD, Taker::Call), None);
        assert_eq!(outbox(&a).len(), before);
        // Our own way is nobody's business, and later it is no news to anybody.
        a.live().cut = false;
        assert_eq!(waiting(&a, 1).0, 1);
        a.live().cut = true;
        a.live().hush.clear();
        assert!(choose(&a, 1, HELD, Taker::Call).is_some());
        assert_eq!(outbox(&a).len(), before + 1);
    }

    /// The number of a letter that was never written has gone to a letter for somebody else.
    #[test]
    fn a_letter_goes_only_to_its_own_contact() {
        let (_dir, a, _b) = friends("foreign-number");
        a.send_text(1, "привет").unwrap();
        let seq = choose(&a, 1, HELD, Taker::Call).unwrap();
        assert!(ready(&a, 2, seq).is_none());
        assert!(ready(&a, 1, seq).is_some());
        // An answer about another envelope says nothing about the one that is on its way now.
        a.live().outbox.get_mut(&seq).unwrap().given = Some([7; 8]);
        finish(&a, seq, [9; 8], At::Theirs).unwrap();
        let live = a.live();
        let meta = &live.outbox[&seq];
        assert!(meta.calling() && meta.given == Some([7; 8]) && !meta.placed);
    }

    /// The mailbox has taken the letter, and the disk does not let us note it.
    #[test]
    fn what_could_not_be_noted_is_still_unsent() {
        let (_dir, a, _b) = friends("not-noted");
        a.send_text(1, "привет").unwrap();
        let (seq, item) = sealed(&a, |o| o.message.is_some());
        let taken = || finish(&a, seq, record_id(item.envelope.as_deref().unwrap()), At::Ours);
        a.db.full.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(taken().is_err() && a.is_busy() && a.live().outbox[&seq].fresh());
        a.db.full.store(false, std::sync::atomic::Ordering::Relaxed);
        // Nor is it given to the person again at once: both phones would do nothing else until there is room.
        let id = record_id(item.envelope.as_deref().unwrap());
        a.live().outbox.get_mut(&seq).unwrap().given = Some(id);
        a.db.full.store(true, std::sync::atomic::Ordering::Relaxed);
        super::taken(&a, 1, &id);
        a.db.full.store(false, std::sync::atomic::Ordering::Relaxed);
        // The receipt for another one does not set it free.
        super::taken(&a, 1, &[0; 8]);
        assert!(choose(&a, 1, HELD, Taker::Poll).is_none());
        taken().unwrap();
        assert!(!a.is_busy());
    }

    /// They have a mailbox, but it was silent, and the letter was left in ours.
    #[test]
    fn a_restarted_mailbox_gives_back_what_lay_in_it() {
        for (at, back) in [(At::Spare(false), true), (At::Ours, true), (At::Theirs, false)] {
            let (_dir, a, _b) = friends("lost-there");
            a.send_text(1, "привет").unwrap();
            let (seq, item) = sealed(&a, |o| o.message.is_some());
            finish(&a, seq, record_id(item.envelope.as_deref().unwrap()), at).unwrap();
            let due = || a.live().outbox[&seq].next_ms <= now_ms();
            assert!(!due());
            lost_there(&a);
            assert_eq!(due(), back, "{at:?}");
        }
    }

    /// The letter lies with them, but their mailbox had no room for the file.
    #[test]
    fn pieces_in_a_restarted_mailbox_go_there_again() {
        let (_dir, a, _b) = friends("lost-pieces");
        let theirs = m::MailTo { at: [5; 32], ticket: zeroize::Zeroizing::new([1; 48]) };
        change(&a, |c| c.place.mailbox = Some(theirs.clone()));
        a.send_media(1, vec![1; 100], m::Kind::Photo { width: 1, height: 1 }).unwrap();
        let (key, u) = a.db.scan::<Upload>(&m::uploads()).unwrap().remove(0);
        for (round, turn, back) in [(0, 0, 0), (1, 1, 1)] {
            let placed = Upload { round, turn, left: Vec::new(), ..u.clone() };
            a.db.write(|t| t.put(&key, &placed)).unwrap();
            a.db.write(lost_for_good).unwrap();
            let now: Upload = a.db.get(&key).unwrap().unwrap();
            assert_eq!((now.left.len(), now.round), (back, round + back as u32));
        }
    }

    fn sealed(c: &Client, want: impl Fn(&Outgoing) -> bool) -> (u64, Outgoing) {
        let (key, _) = outbox(c).into_iter().rfind(|(_, o)| want(o)).unwrap();
        let seq = m::seq_of(&key);
        (seq, c.db.write(|t| seal(t, seq)).unwrap().unwrap().0)
    }

    fn accepted(c: &Client, seq: u64, item: &Outgoing, stored: bool) -> Option<Outgoing> {
        let sent = record_id(item.envelope.as_deref().unwrap());
        let at = if stored { At::Theirs } else { At::Person };
        c.db.write(|t| record(t, seq, sent, at, stored)).unwrap().0
    }

    #[test]
    fn late_answer_is_not_counted_for_the_new_queue() {
        let (_dir, _a, b) = friends("late-answer");
        b.send_text(1, "раз").unwrap();
        let (seq, item) = sealed(&b, |o| o.message.is_some());
        let mut c = contact(&b);
        let fresh = c.send.as_ref().unwrap().secret().clone();
        b.db.write(|t: &mut Tx<'_>| places::switch(&b, t, &mut c, 1, fresh)).unwrap();
        let after = accepted(&b, seq, &item, false).unwrap();
        assert!(after.tries == 0 && after.envelope.is_none());
        let refused = |item: &Outgoing| {
            let sent = record_id(item.envelope.as_deref().unwrap());
            let pause = reject(&b, seq, &sent, MAX_PAUSE);
            (pause, waiting(&b, 1).0)
        };
        let take = || b.live().outbox.get_mut(&seq).unwrap().calling = true;
        take();
        assert_eq!(refused(&item), (Duration::ZERO, 1), "the new queue has refused nothing");
        let (_, item) = sealed(&b, |o| o.message.is_some());
        take();
        b.live().outbox.get_mut(&seq).unwrap().release();
        assert_eq!(refused(&item), (Duration::ZERO, 1), "the session is ready since then");
        take();
        assert_eq!(refused(&item), (MAX_PAUSE, 0));
        assert_eq!(choose(&b, 1, HELD, Taker::Call), None);
        assert_eq!(
            choose(&b, 1, HELD, Taker::Poll),
            Some(seq),
            "whoever comes themselves takes it"
        );
        b.live().outbox.get_mut(&seq).unwrap().held = None;
        let direct = accepted(&b, seq, &item, false).unwrap();
        assert!(direct.tries == 1 && direct.next_ms <= now_ms() + RETRY_MS);
        let (_, item) = sealed(&b, |o| o.message.is_some());
        let stored = accepted(&b, seq, &item, true).unwrap();
        assert!(stored.next_ms > now_ms() + MAX_RETRY_MS / 2, "will not be lost from the box");
    }

    /// A full disk keeps what is over in the queue.
    #[test]
    fn what_is_over_does_not_go_even_if_it_is_still_here() {
        let (_dir, _a, b) = friends("over");
        b.send_text(1, "раз").unwrap();
        let (seq, item) = sealed(&b, |o| o.message.is_some());
        let old = Outgoing { created_ms: now_ms() - GIVE_UP_MS - DAY_MS, ..item };
        b.db.write(|t| t.put(&m::out_item(seq), &old)).unwrap();
        assert!(ready(&b, 1, seq).is_none() && b.live().outbox.contains_key(&seq));
        expire(&b).unwrap();
        assert!(!b.live().outbox.contains_key(&seq));
    }

    /// The clock was a year ahead when the letter was written.
    #[test]
    fn a_clock_put_right_does_not_hold_the_letters_back() {
        let (_dir, a, b) = friends("clock");
        b.send_text(1, "раз").unwrap();
        let seq = sealed(&b, |o| o.message.is_some()).0;
        let later = now_ms() + 365 * DAY_MS;
        b.db.write::<_, DbError>(|t| {
            let item: Outgoing = t.get(&m::out_item(seq))?.unwrap();
            t.put(&m::out_item(seq), &Outgoing { created_ms: later, next_ms: later, ..item })
        })
        .unwrap();
        b.live().outbox.get_mut(&seq).unwrap().next_ms = later;
        assert_eq!(choose(&b, 1, HELD, Taker::Call), None);
        // The same with a file that is on its way to us.
        a.send_media(1, vec![9; 50_000], Kind::Voice { ms: 1 }).unwrap();
        let mut letters = parse_bundle(&a.export_bundle().unwrap()).unwrap();
        letters.retain(|r| r.kind == 1);
        b.import_bundle(&crate::testkit::bundle(&letters)).unwrap();
        let file = || b.db.scan::<Download>(&m::downloads()).unwrap().remove(0);
        let (key, d) = file();
        b.db.write(|t| t.put(&key, &Download { created_ms: later, next_ms: later, ..d })).unwrap();
        expire(&b).unwrap();
        assert!(file().1.next_ms <= now_ms() && file().1.created_ms <= now_ms());
        assert_eq!(choose(&b, 1, HELD, Taker::Call), Some(seq));
        let item: Outgoing = b.db.get(&m::out_item(seq)).unwrap().unwrap();
        assert!(item.created_ms <= now_ms());
    }

    #[test]
    fn receipts_stay_for_those_who_carry_files() {
        let (_dir, a, b) = friends("receipts");
        b.send_text(1, "раз").unwrap();
        a.send_text(1, "раньше подтверждения").unwrap();
        carry(&b, &a);
        queue_receipt(&a, 1).unwrap();
        let (seq, item) = sealed(&a, |o| o.once);
        let kept = accepted(&a, seq, &item, false).unwrap();
        assert_eq!(kept.next_ms, u64::MAX, "does not go to the network a second time");

        let first = parse_bundle(&a.export_bundle().unwrap()).unwrap();
        let first = first.into_iter().find(|r| r.kind == 1).unwrap();
        assert!(outbox(&a).iter().any(|(_, o)| o.once && o.envelope == Some(first.data.clone())));
        carry(&a, &b);
        assert_eq!(b.messages(1, 9).unwrap()[0].status, MessageStatus::Delivered);

        change(&a, |c| c.near_day = today() - NEAR_DAYS - 1);
        let (seq, item) = sealed(&a, |o| o.once);
        assert!(
            accepted(&a, seq, &item, false).is_none(),
            "who has a network does not need it twice"
        );
    }

    /// One part went by file, the network accepted the other: the message is not waiting to be sent any more.
    #[test]
    fn parts_may_travel_different_ways() {
        let (_dir, _a, b) = friends("two-ways");
        b.send_text(1, "я".repeat(1000)).unwrap();
        let parts = outbox(&b);
        assert_eq!(parts.len(), 3);
        let id = |o: &Outgoing| match &o.payload {
            Payload::Content { id, .. } => *id,
            Payload::Handshake { .. } => panic!(),
        };
        b.db.write(|t| acknowledged(&b, t, 1, &[id(&parts[0].1)])).unwrap();
        let status = || b.messages(1, 1).unwrap()[0].status;
        for (key, _) in &parts[1..] {
            assert_eq!(status(), MessageStatus::Waiting);
            let seq = m::seq_of(key);
            let item = b.db.write(|t| seal(t, seq)).unwrap().unwrap().0;
            accepted(&b, seq, &item, false);
        }
        assert_eq!(status(), MessageStatus::Sent);
    }

    /// A file announced by a letter in a mailbox is "sent" only together with its chunks.
    #[test]
    fn file_follows_its_letter_into_the_mailbox() {
        let (_dir, _a, b) = friends("file-box");
        b.send_media(1, vec![1; 40_000], Kind::Voice { ms: 1 }).unwrap();
        let left = || b.db.scan::<Upload>(&m::uploads()).unwrap()[0].1.left.len();
        assert_eq!(left(), 0, "usually they take it themselves");
        let (seq, item) = sealed(&b, |o| o.message.is_some());
        accepted(&b, seq, &item, true).unwrap();
        assert_eq!((left(), b.messages(1, 1).unwrap()[0].status), (3, MessageStatus::Waiting));
        let (seq, item) = sealed(&b, |o| o.message.is_some());
        accepted(&b, seq, &item, false).unwrap();
        assert_eq!(
            b.messages(1, 1).unwrap()[0].unplaced,
            1,
            "a repeated letter does not replace the chunks"
        );
    }

    /// Confirmations and addresses alternate with letters, new goes before repeats, the busy is not taken.
    #[test]
    fn order_of_letters() {
        let (_dir, _a, b) = friends("order");
        let meta = |(seq, contact, urgent, placed, next_ms)| {
            let mut meta =
                Meta::of(&Outgoing::new(contact, Payload::Handshake { plain: vec![] }, 0));
            (meta.handshake, meta.message) = (false, Some(1));
            (meta.urgent, meta.placed, meta.next_ms) = (urgent, placed, next_ms);
            (seq, meta)
        };
        let later = now_ms() + 60_000;
        let all = [
            (1, 1, false, true, 1),
            (2, 1, false, false, 3),
            (3, 1, false, false, 2),
            (4, 1, true, false, 4),
            (5, 2, true, false, 1),
            (6, 1, false, false, later),
            (7, 1, true, false, 5),
        ];
        b.live().outbox = all.map(meta).into();
        assert_eq!(waiting(&b, 1).0, 5);
        let sent: Vec<_> = std::iter::from_fn(|| choose(&b, 1, HELD, Taker::Call)).collect();
        assert_eq!(sent, [4, 3, 7, 2, 1]);
        let (due, next) = waiting(&b, 1);
        assert!(due == 0 && next.unwrap() <= HELD && next.unwrap() > HELD / 2);
        postpone(&b, 2, Duration::ZERO);
        assert_eq!(choose(&b, 1, HELD, Taker::Call), Some(2), "what was released is taken again");

        // After a meeting the retry is near, and what was given out for good does not come back.
        let mut live = b.live();
        live.outbox.get_mut(&1).unwrap().next_ms = now_ms() + MAX_RETRY_MS;
        live.outbox.get_mut(&2).unwrap().next_ms = u64::MAX;
        // Given to their poll, and the connection died with the network.
        live.outbox.get_mut(&3).unwrap().release();
        live.outbox.get_mut(&3).unwrap().held = Some(Instant::now() + HELD);
        together(&mut live, 1, true);
        assert!(live.outbox[&3].hold(Taker::Call).is_zero());
        assert!(live.outbox[&1].next_ms <= now_ms() + SOON_MS);
        assert_eq!((live.outbox[&2].next_ms, live.outbox[&5].next_ms), (u64::MAX, 1));
    }

    /// Letters written in one millisecond stay in order, even if they came in reverse.
    #[test]
    fn letters_of_one_moment_keep_their_order() {
        let (_dir, a, b) = friends("moment");
        let sent: Vec<String> = (0..20).map(|i| format!("{i}")).collect();
        for text in &sent {
            b.send_text(1, text).unwrap();
        }
        let bundle = parse_bundle(&b.export_bundle().unwrap()).unwrap();
        for r in bundle.iter().rev().filter(|r| r.kind == 1) {
            crate::inbox::receive(&a, 1, &r.data).unwrap();
        }
        assert_eq!(crate::testkit::texts(&a), sent);
    }

    /// After a disk failure the number of a cancelled record goes to the next one: the old one will not throw it away.
    #[test]
    fn cancelled_record_does_not_take_the_next_one_with_it() {
        let (_dir, _a, b) = friends("ghost");
        let filler = || vec![Body::Queue { number: 0, secret: zeroize::Zeroizing::new([1; 32]) }];
        let cancelled = b.db.write(|t| {
            b.enqueue(t, 1, filler())?;
            Err::<(), _>(ClientError::Db(crate::db::DbError::Io))
        });
        assert!(cancelled.is_err());
        let ghost = *b.live().outbox.keys().next().unwrap();
        assert!(ready(&b, 1, ghost).is_none() && b.live().outbox.is_empty());
        b.db.write(|t| b.enqueue(t, 1, filler())).unwrap();
        assert!(b.live().outbox.contains_key(&ghost), "same number, different letter");
    }

    /// The other side is left without a network while we are still calling: a stranger who came for the letter will get it, and
    /// it is not given to them twice in a row.
    #[test]
    fn letter_on_the_line_is_given_to_a_carrier() {
        let (_dir, _a, b) = friends("carrier");
        b.send_text(1, "раз").unwrap();
        let seq = choose(&b, 1, HELD, Taker::Call).unwrap();
        assert!(hand(&b, 1, Taker::Poll).is_none(), "they are about to get it from us themselves");
        let envelope = hand(&b, 1, Taker::Carrier).unwrap();
        assert!(hand(&b, 1, Taker::Carrier).is_none());
        postpone(&b, seq, Duration::ZERO);
        assert!(
            choose(&b, 1, HELD, Taker::Call).is_none(),
            "the call dropped but the letter is on the way"
        );
        taken(&b, 1, &record_id(&envelope));
        assert_eq!(b.messages(1, 1).unwrap()[0].status, MessageStatus::Sent);
    }

    /// A poll through a neighbor was repeated: the answer is the same record, not the next in the queue.
    #[test]
    fn repeated_poll_gets_the_same_record() {
        let (_dir, a, b) = friends("repeated");
        b.send_text(1, "раз").unwrap();
        a.send_text(1, "встречное").unwrap();
        let theirs = hand(&a, 1, Taker::Poll).unwrap();
        crate::inbox::receive(&b, 1, &theirs).unwrap();
        // The receipt record goes first, the letter after it.
        let first = hand(&b, 1, Taker::Carrier).unwrap();
        for _ in 0..3 {
            taken(&b, 1, &[0; 8]);
            assert!(hand(&b, 1, Taker::Carrier).unwrap() == first);
        }
        taken(&b, 1, &record_id(&first));
        assert!(hand(&b, 1, Taker::Carrier).unwrap() != first);
    }

    /// What was given to a poll waits for a confirmation; without one it is given again, with one no more.
    #[test]
    fn handed_letter_is_kept_until_it_is_taken() {
        let (_dir, _a, b) = friends("handed");
        b.send_text(1, "раз").unwrap();
        let first = hand(&b, 1, Taker::Poll).unwrap();
        assert!(hand(&b, 1, Taker::Poll).is_none(), "while we wait, we do not give it twice");
        taken(&b, 1, &[0; 8]);
        assert_eq!(
            hand(&b, 1, Taker::Poll).unwrap(),
            first,
            "came back without it: the same envelope"
        );
        taken(&b, 2, &record_id(&first));
        assert_eq!(b.messages(1, 1).unwrap()[0].status, MessageStatus::Waiting);
        taken(&b, 1, &record_id(&first));
        assert_eq!(b.messages(1, 1).unwrap()[0].status, MessageStatus::Sent);
        assert!(hand(&b, 1, Taker::Poll).is_none());
        // Records for a contact without a shared key are put off and do not hold up the others.
        let (other, _) = b.invite("Вера").unwrap();
        b.send_text(other, "рано").unwrap();
        assert!(hand(&b, other, Taker::Poll).is_none());
        b.live().outbox.values_mut().for_each(Meta::release);
        assert!(hand(&b, other, Taker::Carrier).is_none());
    }
}
