//! Handling envelopes: handshake, messages, confirmations.

use std::collections::HashSet;

use msgr_net::crypto::h384;
use zeroize::Zeroizing;

use crate::client::{Client, ClientError, Event, Result, now_ms, today};
use crate::content::{Body as Wire, Content, MessageId, is_emoji, letter_tag};
use crate::db::{DbError, Tx};
use crate::envelope::{fragments, parse_fragment};
use crate::handshake::{accept, finish, respond};
use crate::invite::Invite;
use crate::model::{
    self as m, About, Body, Checklist, Contact, Group, Inbox, Message, MessageStatus, Partial,
    Reaction, Stage,
};
use crate::styled::Styled;
use crate::{
    attachments, backup, blocked, cards, fading, groups, meeting, outbox, places, reactions,
    stories,
};

/// Records wait this many days in mailboxes and with neighbors, and one more for clocks that are behind.
pub(crate) const KEEP_DAYS: u32 = 15;
pub(crate) const SEEN_MS: u64 = 40 * 86_400_000;
const MAX_PARTIALS: usize = 64;
/// The lifetime of a prekey from §4.
const INVITE_DAYS: u32 = 8;
/// They have answered, but have written nothing yet: they may be away, but not for ever, and all this time we keep
/// one more service for them.
pub(crate) const PROOF_DAYS: u32 = 60;
/// An invitation that was never answered. Those we know from a copy are asked again and again: `places::renew`.
pub(crate) fn expired(c: &Contact) -> bool {
    if c.restored {
        return false;
    }
    let days = match &c.stage {
        Stage::Invited { answered: Some(_), .. } => PROOF_DAYS,
        Stage::Invited { .. } | Stage::Joining { .. } => INVITE_DAYS,
        Stage::Active => return false,
    };
    today() > c.created_day + days
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Found {
    /// Opened by the ratchet: it cannot be slipped in a second time.
    New,
    /// A repeat, a forgery or a piece of the handshake.
    Other,
    Alien,
}

/// Handles an envelope for a contact. `Ok` means the envelope is not needed any more, even if it was garbage; `Err` means it
/// could not be saved and must be handed over again.
pub(crate) fn receive(client: &Client, contact: u32, envelope: &[u8]) -> Result<Found> {
    let mut after = After::default();
    let opened = client.db.write(|t| {
        let Some(mut c) = Contact::load(t, contact)? else { return Ok(Found::Alien) };
        let opened = c.inboxes()?.iter().find_map(|q| q.open(envelope).ok());
        let Some((plain, salt)) = opened else { return Ok(Found::Alien) };
        // Without the internet, records that we would not come for ourselves any more also end up here.
        if expired(&c) {
            return Err(ClientError::Expired);
        }
        match plain.first() {
            Some(1) => decrypt(client, t, &mut c, &plain, &salt, &mut after)?,
            Some(2) => {
                handshake(client, t, &mut c, &plain, &mut after)?;
                return Ok(Found::Other);
            }
            _ => return Err(ClientError::BadInput),
        }
        Ok(Found::New)
    });
    let found = match opened {
        Ok(found @ (Found::New | Found::Other)) => found,
        // A repeat, a forgery, a foreign version: the whole transaction is rolled back, the record is dropped.
        Err(e) if !matches!(e, ClientError::Db(_)) => return Ok(Found::Other),
        other => return other,
    };
    after.done(client);
    Ok(found)
}

/// What to do when the transaction completes: a rollback would not undo it.
#[derive(Default)]
pub(crate) struct After {
    pub events: Vec<Event>,
    /// Records removed from the send queue.
    pub gone: Vec<u64>,
    /// Contacts that are no more.
    pub erased: Vec<u32>,
    /// Addresses or queues have changed.
    pub reread: bool,
    /// The session is ready: letters written before it had nothing to be sealed with and were put off.
    pub ready: Option<u32>,
    /// It is time to tell someone where to look for us, and maybe to close the invitation address.
    pub renew: bool,
    /// The members of a group or our acquaintances have changed.
    pub tend: bool,
    /// Their service is another one: what failed at the former says nothing about it.
    pub moved: Option<u32>,
    /// Groups that have used up their turn for this hour.
    pub caught_up: Vec<u32>,
}

impl After {
    /// The letter is already saved, and an error here changes nothing about that: `chores` will try the move and the groups
    /// again.
    pub fn done(self, client: &Client) {
        {
            let mut live = client.live();
            live.outbox.retain(|seq, _| !self.gone.contains(seq));
            live.caught_up.extend(self.caught_up.iter().map(|id| (*id, std::time::Instant::now())));
            for id in &self.erased {
                live.acks.remove(id);
                live.peers.remove(id);
            }
            if let Some(id) = self.ready {
                let ours = live.outbox.values_mut().filter(|i| i.contact == id);
                ours.for_each(outbox::Meta::release);
            }
        }
        if self.reread {
            client.reread();
        }
        if let Some(id) = self.moved {
            client.anew(id);
        }
        if self.renew {
            let _ = places::renew(client, today());
        }
        if self.tend {
            let _ = groups::tend(client);
        }
        if self.events.contains(&Event::Stories) {
            // One may have come a moment before its end.
            client.aging.notify_one();
        }
        self.events.into_iter().for_each(|e| client.emit(e));
        client.wake.notify_waiters();
    }
}

/// A letter that was waiting for a new list of group members. If it is still early, it waits further. `true`: the groups have
/// to be put in order. By whoever asks, when all are done: from here, each letter would begin that inside the one before it.
pub(crate) fn again(client: &Client, key: &[u8]) -> Result<bool> {
    let mut after = After::default();
    client.db.write(|t| {
        let id = key.get(1..5).and_then(|id| id.try_into().ok()).map(u32::from_be_bytes);
        let contact = id.map(|id| Contact::load(t, id)).transpose()?.flatten();
        let held: Option<(u64, Zeroizing<Vec<u8>>)> = t.get(key)?;
        let (Some(mut c), Some((_, raw))) = (contact, held) else { return Ok(t.del(key)?) };
        let content = Content::decode(&raw)?;
        if !groups::to_hold(client, t, &c, &content)? {
            t.del(key)?;
            take(client, t, &mut c, content, &mut after)?;
        }
        Ok::<_, ClientError>(())
    })?;
    let tend = std::mem::take(&mut after.tend);
    after.done(client);
    Ok(tend)
}

fn decrypt(
    client: &Client,
    t: &mut Tx<'_>,
    c: &mut Contact,
    plain: &[u8],
    salt: &[u8; 24],
    after: &mut After,
) -> Result<()> {
    let ratchet = c.ratchet.as_mut().ok_or(ClientError::BadInput)?;
    let raw = ratchet.decrypt(plain, salt)?;
    let first = !matches!(c.stage, Stage::Active);
    if first {
        // The first message on the final key proves the other side's identity (§4, step 4).
        (c.stage, c.restored) = (Stage::Active, false);
        after.ready = Some(c.id);
        // The queue from the link is not needed any more.
        let last = c.recv.len().saturating_sub(1);
        c.recv.drain(..last);
        (after.reread, after.renew, after.tend) = (true, true, true);
        after.gone.extend(outbox::drop_handshake(client, t, c)?);
        inherit_verification(t, c)?;
        after.events.push(Event::Contacts);
    }
    c.save(t)?;
    if first {
        groups::remind_again(client, t, c, after)?;
    }
    let content = Content::decode(&raw)?;
    if let Wire::Received(ids) = &content.body {
        let done = outbox::acknowledged(client, t, c.id, ids)?;
        // They know our new place: if they were the last, the former one is closed now.
        after.renew |= Contact::load(t, c.id)?.is_some_and(|now| now.told > c.told);
        // The confirmation could also be about a new address or a file.
        after.reread |= !done.is_empty();
        let chats: HashSet<u32> = done.iter().map(|(_, chat)| *chat).collect();
        after.gone.extend(done.into_iter().map(|(seq, _)| seq));
        after.events.extend(chats.into_iter().map(Event::Messages).chain([Event::Status]));
        return Ok(());
    }
    if groups::to_hold(client, t, c, &content)? {
        return groups::hold(client, t, c, &content);
    }
    take(client, t, c, content, after)
}

/// A letter that can already be understood.
fn take(
    client: &Client,
    t: &mut Tx<'_>,
    c: &mut Contact,
    content: Content,
    after: &mut After,
) -> Result<()> {
    // One person may have two contacts, and could start a letter to a group in one and finish it in the other: we recognize
    // them by the fingerprint.
    let mut who = m::who(c.id, None);
    let (chat, from, body) = match content.body {
        Wire::Group { group, epoch, list, body } => {
            let known = match groups::letter(client, t, c, (&group, epoch, list), after)? {
                // We have left, and a file of that time is still on its way: a receipt would take it from the sender.
                None => groups::before(t, c, &group, &content.id)?,
                known => known,
            };
            match known {
                Some((chat, from)) => {
                    who = m::who(chat, Some(&t.name(&from.0[..])?));
                    (chat, Some(from), *body)
                }
                None => {
                    // Another copy may come when we are in the group again, and it must not pass for a new letter.
                    who = groups::place(t, c, &group)?.unwrap_or(who);
                    (c.id, None, Wire::Unknown)
                }
            }
        }
        body => (c.id, None, body),
    };
    // Nothing is common any more with somebody who was deleted: only what keeps the connection matters.
    let over = c.dropped && c.hidden && from.is_none() && groups::shared(t, c)?.is_none();
    let blocked = blocked::is(t, c.peer.as_ref())?;
    let (seconds, body) = match body {
        Wire::Fading { seconds, body } => (seconds, *body),
        body => (0, body),
    };
    let (reply, body) = match body {
        Wire::Reply { to, body } => (Some(to), *body),
        body => (None, body),
    };
    let (about, body) = match body {
        // Stories are between two: nobody answers them in a group.
        Wire::Answer { story: id, reaction, body } if from.is_none() => {
            (Some(About { id, reaction }), *body)
        }
        body => (None, body),
    };
    let name = t.name(&content.id)?;
    let seen = m::seen(&who, &name);
    let mut before = t.get::<u64>(&seen)?;
    if before.is_none() && matches!(body, Wire::Media(_)) {
        // The sender has taken the file back, and that letter came first: see `attachments::enough`.
        before = t.get(&m::seen(&m::who(c.id, None), &name))?;
    }
    // Marks are kept for a time, and the clock may jump over it. The letter itself is still here.
    let mut whole = content.id;
    if let Some(part) = whole.last_mut() {
        *part = 0;
    }
    let author = from.as_ref().map(|(peer, _)| *peer).or(c.peer).ok_or(DbError::Damaged)?;
    let tag = letter_tag(&author, &whole);
    if before.is_none()
        && let Some(seq) = t.get::<u64>(&m::named(chat, &t.name(&tag)?))?
        && let Some(msg) = t.get::<Message>(&m::message(chat, seq))?
    {
        let lost = matches!(msg.status, MessageStatus::Failed | MessageStatus::Cancelled);
        let mark = if lost { attachments::never() } else { now_ms() };
        t.put(&seen, &mark)?;
        before = Some(mark);
    }
    let repeated = before.is_some();
    let stays = match &body {
        // A file of the group we have left may still be loading.
        Wire::Affair(..) | Wire::Place(_) | Wire::Queue { .. } | Wire::Enough(_) => true,
        // They tell the profile once, and the person may come back: see `cards::came`.
        Wire::Profile(_) => !blocked,
        // Without the list nobody in the group would be heard.
        Wire::Roster { .. } => !over,
        // One that was here before may be still on its way or have been refused, and only the sender has it.
        Wire::Media(_) if repeated => true,
        _ => !over && !blocked,
    };
    let body = if stays { body } else { Wire::Unknown };
    // An attachment is confirmed when the file is assembled: until then the sender must keep it for us.
    let early = if let Wire::Media(_) | Wire::Profile(_) = &body {
        let awaited = attachments::awaited(t, &seen)?;
        let waiting = awaited.is_some();
        if let (Some(d), Wire::Media(media)) = (awaited, &body) {
            let moved = attachments::redirect(t, d, c, media)?;
            after.reread |= moved;
            // Chunks under the new key could have come through people nearby before the letter.
            client.live().recheck |= moved;
        }
        waiting || before.is_none_or(|time| time & attachments::LOST != 0)
    } else {
        false
    };
    if !early {
        c.owe(content.id);
        // Each time: a receipt that the disk once refused waits for this.
        client.live().acks.insert(c.id);
    }
    if repeated {
        return Ok(c.save(t)?);
    }
    t.put(&seen, &now_ms())?;
    let listed = matches!(body, Wire::List { .. });
    let body = match body {
        Wire::Text { part, parts, bytes } | Wire::List { part, parts, bytes } => {
            let mark = (&seen[..], seconds > 0);
            match join_parts(t, &who, &content.id, (part, parts), bytes, mark)? {
                Some(whole) => {
                    let text = String::from_utf8(whole).map_err(|_| ClientError::BadInput)?;
                    Some(if listed {
                        Body::List(Checklist::read(&text).ok_or(ClientError::BadInput)?)
                    } else {
                        Body::Text(Styled::read(&text))
                    })
                }
                None => None,
            }
        }
        Wire::Media(media) => {
            client.live().recheck = true;
            Some(attachments::start_download(t, c.id, chat, content.id, seen, media)?)
        }
        Wire::Spot(spot) => Some(Body::Spot(spot)),
        Wire::Sticker(sticker) => Some(Body::Sticker(sticker)),
        Wire::Roster { part, parts, bytes } => {
            if let Some(whole) =
                join_parts(t, &who, &content.id, (part, parts), bytes, (&seen, false))?
            {
                groups::install(client, t, c, &whole, after)?;
            }
            None
        }
        Wire::Affair(group, affair) => {
            groups::affair(client, t, c, &group, affair, after)?;
            None
        }
        Wire::Place(place) => {
            if place.number > c.place.number {
                // They will not look into the old mailbox any more.
                if place.mailbox != c.place.mailbox {
                    outbox::reseal(client, t, c.id)?;
                    // A story can come before the news of where it is.
                    client.live().arrived.insert(c.id);
                }
                if place.service != c.place.service {
                    outbox::readdress(client, t, c.id)?;
                    after.moved = Some(c.id);
                }
                c.place = place;
                after.reread = true;
            }
            None
        }
        Wire::Queue { number, secret } => {
            places::switch(client, t, c, number, secret)?;
            after.reread = true;
            None
        }
        Wire::Timer { number, seconds } => {
            fading::told(client, t, c, (number, seconds), after)?;
            None
        }
        body @ (Wire::Reaction { .. } | Wire::Ticks { .. } | Wire::Pin { .. }) => {
            if let Some(peer) = from.as_ref().map(|(peer, _)| *peer).or(c.peer)
                && let Some((to, said)) = reactions::said(body)
                && let Some(time_ms) = reactions::timely(&said, content.time_ms, now_ms())
            {
                let new = Reaction { peer, said, time_ms, id: content.id };
                reactions::put(t, chat, &to, new, false, after)?;
            }
            None
        }
        Wire::Enough(id) => {
            attachments::enough(client, t, c.id, &id, after)?;
            None
        }
        Wire::Story(media) => {
            stories::came(t, c, (&content.id, content.time_ms), media, seen, after)?;
            None
        }
        Wire::Watched(id) => {
            stories::watched(t, c.id, &id, content.time_ms, after)?;
            None
        }
        Wire::Profile(said) => {
            if cards::came(t, c, (content.id, content.time_ms, seen), said)? {
                c.owe(content.id);
                client.live().acks.insert(c.id);
            } else {
                // The pieces of its photo may have come nearby before it.
                client.live().recheck = true;
            }
            // A new name is a line in the chat.
            after.events.extend([Event::Messages(chat), Event::Contacts]);
            None
        }
        Wire::Met(glimpse) => {
            if meeting::seen(&client.identity, c.id, &glimpse)? {
                c.verified = true;
                // The same person under another name here too, as in `set_verified`.
                for (_, mut other) in t.scan::<Contact>(&m::contacts())? {
                    if other.id != c.id && other.peer.is_some() && other.peer == c.peer {
                        other.verified = true;
                        other.save(t)?;
                    }
                }
                after.events.push(Event::Contacts);
            }
            None
        }
        Wire::Unknown
        | Wire::Received(_)
        | Wire::Group { .. }
        | Wire::Fading { .. }
        | Wire::Reply { .. }
        | Wire::Answer { .. } => None,
    };
    if let Some(body) = body {
        // The attachment already got its number when it was queued for upload: it is also the message number.
        let seq = match &body {
            Body::Media { blob, .. } => *blob,
            _ => t.next(m::COUNTER)?,
        };
        // We trust the other side's clock only about the past: a message "from the future" would stick to the end.
        let mut msg = Message::new(seq, content.time_ms.min(now_ms()), body, None);
        // A message has one number, whichever of its parts comes last.
        (msg.id, msg.tag, msg.from, msg.reply) = (whole, tag, from, reply);
        msg.story = about.map(|a| About { reaction: a.reaction && smiles(&msg.body), ..a });
        fading::keep(t, chat, &msg, seconds)?;
        fading::unread(t, chat, seq)?;
        if let Some(mut g) = Group::load(t, chat)? {
            g.unread += 1;
            g.save(t)?;
        } else {
            // A group member wrote in private: now this is an ordinary contact.
            if c.hidden {
                // Their stories may have overtaken the letter.
                (after.reread, _) = (true, after.events.push(Event::Stories));
            }
            (c.unread, c.hidden) = (c.unread + 1, false);
            fading::compare(client, t, chat, seconds)?;
        }
        after.events.extend([Event::Messages(chat), Event::Contacts]);
    }
    Ok(c.save(t)?)
}

/// What is shown as a reaction must be one.
fn smiles(body: &Body) -> bool {
    matches!(body, Body::Text(text) if is_emoji(&text.plain()))
}

/// The identity was already verified in another contact (for example, before a restore from the seed).
pub(crate) fn inherit_verification(t: &Tx<'_>, c: &mut Contact) -> Result<()> {
    let known = t.scan::<Contact>(&m::contacts())?;
    let same = |o: &&Contact| o.id != c.id && o.peer.is_some() && o.peer == c.peer;
    let same: Vec<_> = known.iter().map(|(_, o)| o).filter(same).collect();
    c.verified |= same.iter().any(|o| o.verified);
    // Deleted, they are deleted here too: a group that brings them again does not make them ours.
    c.dropped |= c.hidden && !same.is_empty() && same.iter().all(|o| o.dropped);
    Ok(())
}

fn join_parts(
    t: &mut Tx<'_>,
    who: &[u8],
    id: &MessageId,
    (part, parts): (u8, u8),
    bytes: Vec<u8>,
    (mark, fades): (&[u8], bool),
) -> Result<Option<Vec<u8>>> {
    if parts == 1 {
        return Ok(Some(bytes));
    }
    {
        let (common, _) = id.split_at_checked(15).ok_or(ClientError::Internal)?;
        let key = m::partial(who, &t.name(common)?);
        let mut have = match t.get::<Partial>(&key)? {
            Some(have) => have,
            // No room: the part is not confirmed, and it will come again.
            None if t.keys(&m::partials(who))?.len() >= MAX_PARTIALS => {
                return Err(ClientError::TooLarge);
            }
            None => {
                let parts = vec![None; parts.into()];
                Partial { time_ms: now_ms(), parts, marks: Vec::new(), fades }
            }
        };
        if have.parts.len() != usize::from(parts) {
            return Err(ClientError::BadInput);
        }
        if let Some(slot) = have.parts.get_mut(usize::from(part)) {
            *slot = Some(bytes);
        }
        have.marks.push((mark.to_vec(), *id));
        have.fades |= fades;
        match have.parts.iter().cloned().collect::<Option<Vec<_>>>() {
            None => t.put(&key, &have)?,
            Some(all) => {
                t.del(&key)?;
                return Ok(Some(all.concat()));
            }
        }
        Ok(None)
    }
}

fn handshake(
    client: &Client,
    t: &mut Tx<'_>,
    c: &mut Contact,
    plain: &[u8],
    after: &mut After,
) -> Result<()> {
    let fragment = parse_fragment(plain)?;
    let step = fragment.step;
    let whole = c.assembly.add(fragment);
    // The parts survive a restart; the step below saves the contact once more.
    c.save(t)?;
    let Some(msg) = whole else { return Ok(()) };
    let now = u32::try_from(now_ms() / 1000).unwrap_or(u32::MAX);
    match (&mut c.stage, step) {
        (Stage::Joining { secret, inviter, pending: pending @ None }, 1) => {
            let (answer, state) = respond(&client.identity, secret, inviter, &msg, now)?;
            *pending = Some(state);
            let to = Invite::queues(secret)?.to_inviter;
            // They are here: the wait for their last step begins now.
            c.created_day = today();
            c.save(t)?;
            client.enqueue_handshake(t, c.id, &to, fragments(2, &answer)?)?;
        }
        (Stage::Invited { secret, prekey, answered: answered @ None }, 2) => {
            let (answer, session) = accept(&client.identity, secret, prekey, &msg, now)?;
            // An invitation through the group admin is for one person, and the admin has seen them.
            if c.peer.is_some_and(|peer| peer != session.peer) {
                return Err(ClientError::BadInput);
            }
            *answered = Some(h384(&[&msg]));
            // It has done its work, and their last step may be weeks away.
            prekey.forget();
            (c.called, c.made) = (None, t.next(m::COUNTER)?);
            let step3_to = Invite::queues(secret)?.from_inviter;
            c.peer = Some(session.peer);
            c.renew.get_or_insert(session.renew);
            c.ratchet = Some(session.ratchet);
            c.send = Some(session.send);
            if c.restored {
                // It is over for us: a poll for the next step would hang there while letters wait.
                c.recv.iter_mut().for_each(|i| i.retired = i.retired.or(Some(today())));
                // Their first letter is awaited as long as the last step may lie in a mailbox.
                c.created_day = today();
            }
            c.recv.push(Inbox::new(session.recv, today()));
            c.save(t)?;
            client.live().recheck = true;
            after.gone.extend(outbox::drop_handshake(client, t, c)?);
            if c.restored {
                // They may have come back from a copy too, as in `backup::greeted`.
                groups::whole_again(client, t, c.id, after)?;
            }
            client.enqueue_handshake(t, c.id, &step3_to, fragments(3, &answer)?)?;
        }
        (Stage::Joining { pending: Some(pending), .. }, 3) => {
            let session = finish(pending, &msg)?;
            c.renew = Some(session.renew);
            c.ratchet = Some(session.ratchet);
            c.send = Some(session.send);
            c.recv = vec![Inbox::new(session.recv, today())];
            (c.stage, c.made) = (Stage::Active, t.next(m::COUNTER)?);
            inherit_verification(t, c)?;
            c.save(t)?;
            client.live().recheck = true;
            after.gone.extend(outbox::drop_handshake(client, t, c)?);
            groups::remind_again(client, t, c, after)?;
            // The very first letter will prove to the other side that it is us.
            after.gone.extend(places::tell(client, t, c)?);
            after.gone.extend(cards::tell(client, t, c)?);
            (after.tend, after.ready) = (true, Some(c.id));
        }
        _ => {
            if !backup::greeted(client, t, c, step, &msg, after)? {
                return Ok(());
            }
        }
    }
    // They were here a moment ago: our answer does not wait for the next call.
    client.answer(c.id);
    after.reread = true;
    after.events.push(Event::Contacts);
    Ok(())
}

/// Marks of accepted messages and incomplete texts older than the resend period are not needed any more.
pub(crate) fn forget_old(client: &Client) -> Result<()> {
    let limit = now_ms().saturating_sub(SEEN_MS);
    client.db.write(|t| {
        for (key, time) in t.scan::<u64>(&m::seen_all())? {
            if time & !attachments::LOST < limit {
                t.del(&key)?;
            }
        }
        for (key, partial) in t.scan::<Partial>(&m::partials_all())? {
            if partial.time_ms < limit {
                t.del(&key)?;
            }
        }
        for (key, (time, _)) in t.scan::<(u64, Zeroizing<Vec<u8>>)>(&m::held_all())? {
            if time < limit {
                t.del(&key)?;
            }
        }
        Ok::<_, ClientError>(())
    })?;
    Ok(())
}

/// Whether any of our queues opens this envelope (without the internet the recipient is not named).
pub(crate) fn owner(client: &Client, envelope: &[u8]) -> Result<Option<u32>> {
    let contacts = client.db.scan::<Contact>(&m::contacts())?;
    let mine =
        |c: &Contact| c.inboxes().is_ok_and(|all| all.iter().any(|q| q.open(envelope).is_ok()));
    Ok(contacts.into_iter().map(|(_, c)| c).find(mine).map(|c| c.id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::DbError;
    use crate::model::MessageStatus;
    use crate::offline::parse_bundle;
    use crate::testkit::{bundle, carry, contact, friends, outbox as queued, setup, texts};

    /// They answered the invitation and were away for months: a letter brought by hand does not bring it back to life.
    #[test]
    fn a_letter_does_not_revive_what_has_expired() {
        let (_dir, a, b) = setup("revived");
        let (_, link) = a.invite("Борис").unwrap();
        b.join(&link, "Анна").unwrap();
        carry(&a, &b);
        carry(&b, &a);
        // Their last step is made, and the keys that are no longer needed for it are gone.
        let Stage::Invited { prekey, answered: Some(_), .. } = contact(&a).stage else { panic!() };
        let mut spent = prekey.clone();
        spent.forget();
        assert!(postcard::to_allocvec(&prekey) == postcard::to_allocvec(&spent));
        carry(&a, &b);
        b.send_text(1, "привет").unwrap();
        let pass = |days: i64| {
            let day = i64::from(today()) - days;
            crate::testkit::change(&a, |c| c.created_day = day as u32);
        };
        pass(i64::from(PROOF_DAYS) + 1);
        carry(&b, &a);
        assert!(texts(&a).is_empty() && !matches!(contact(&a).stage, Stage::Active));
        pass(i64::from(PROOF_DAYS));
        let again = || {
            for (key, o) in queued(&b) {
                let o = m::Outgoing { envelope: None, ..o };
                b.db.write::<_, DbError>(|t| t.put(&key, &o)).unwrap();
            }
        };
        again();
        carry(&b, &a);
        assert_eq!(texts(&a), ["привет"]);
    }

    /// A part that found no room is not confirmed and comes again.
    #[test]
    fn unfinished_texts_are_limited_without_loss() {
        let (_dir, a, b) = friends("partials");
        let half = |part| Wire::Text { part, parts: 2, bytes: vec![b'a' + part] };
        for _ in 0..=MAX_PARTIALS {
            b.db.write(|t| b.enqueue(t, 1, vec![half(0), half(1)])).unwrap();
        }
        let second = |o: &m::Outgoing| {
            let m::Payload::Content { raw, .. } = &o.payload else { return false };
            matches!(Content::decode(raw).unwrap().body, Wire::Text { part: 1, .. })
        };
        // At first only the first parts get through.
        let held: Vec<_> = queued(&b).into_iter().filter(|(_, o)| second(o)).collect();
        b.db.write::<_, DbError>(|t| held.iter().try_for_each(|(k, _)| t.del(k))).unwrap();
        carry(&b, &a);
        carry(&a, &b);
        assert_eq!(queued(&b).len(), 1, "the extra part is not confirmed");
        assert!(b.live().outbox.len() == held.len() + 1 && texts(&a).is_empty());
        b.db.write::<_, DbError>(|t| held.iter().try_for_each(|(k, o)| t.put(k, o))).unwrap();
        // An hour has passed: the envelope is encrypted anew, the recipient would not parse the same one any more.
        let (key, mut item) = queued(&b).into_iter().find(|(_, o)| !second(o)).unwrap();
        item.sealed_ms = 0;
        b.db.write::<_, DbError>(|t| t.put(&key, &item)).unwrap();
        for _ in 0..3 {
            carry(&b, &a);
            carry(&a, &b);
        }
        assert_eq!(texts(&a), vec!["ab"; MAX_PARTIALS + 1]);
        assert!(queued(&b).is_empty());
    }

    /// A file description is not confirmed while the file itself is on the way, otherwise it would stop being carried.
    #[test]
    fn attachment_is_confirmed_when_it_is_whole() {
        let (_dir, a, b) = friends("media");
        let file = vec![7; 40_000];
        b.send_media(1, file.clone(), m::Kind::Voice { ms: 5 }).unwrap();
        let records = parse_bundle(&b.export_bundle().unwrap()).unwrap();
        let only =
            |kind| -> Vec<_> { records.iter().filter(|r| r.kind == kind).cloned().collect() };
        let status = |c: &Client| c.messages(1, 1).unwrap()[0].status;
        let ready = |c: &Client| {
            let Body::Media { ready, blob, .. } = c.messages(1, 1).unwrap()[0].body else {
                panic!()
            };
            ready.then(|| c.media(blob).unwrap().unwrap())
        };
        // A chunk came before the description: first it is foreign, then it turns out to be ours.
        let chunks = only(3);
        assert_eq!(a.import_bundle(&bundle(&chunks[..1])).unwrap().carried, 1);
        assert_eq!(a.import_bundle(&bundle(&only(1))).unwrap().own, 2);
        for _ in 0..2 {
            carry(&a, &b);
            assert_eq!((ready(&a), status(&b)), (None, MessageStatus::Waiting));
            a.import_bundle(&bundle(&only(1))).unwrap();
        }
        carry(&b, &a);
        assert_eq!(ready(&a), Some(file));
        carry(&a, &b);
        assert_eq!(status(&b), MessageStatus::Delivered);
        assert!(b.db.scan::<m::Upload>(&m::uploads()).unwrap().is_empty());
    }

    /// The other side's file with a handshake step was opened before their link was pasted.
    #[test]
    fn records_that_came_before_the_link_are_not_lost() {
        let (_dir, a, b) = setup("early");
        let (_, link) = a.invite("Борис").unwrap();
        carry(&a, &b);
        assert!(queued(&b).is_empty());
        b.join(&link, "Анна").unwrap();
        assert!(!queued(&b).is_empty(), "the answer to the invitation is ready");
    }

    /// A file was not assembled within two weeks: a repeat of the description must not become "delivered".
    #[test]
    fn lost_attachment_is_never_confirmed() {
        let (_dir, a, b) = friends("lost");
        b.send_media(1, vec![7; 40_000], m::Kind::Voice { ms: 5 }).unwrap();
        let first = |c: &Client| {
            let all = parse_bundle(&c.export_bundle().unwrap()).unwrap();
            all.into_iter().filter(|r| r.kind == 1).collect::<Vec<_>>()
        };
        a.import_bundle(&bundle(&first(&b))).unwrap();
        let (key, d) = a.db.scan::<m::Download>(&m::downloads()).unwrap().remove(0);
        let (seen, before) = (d.seen.clone(), queued(&a).len());
        a.db.write(|t| t.del(&key).and_then(|()| t.put(&seen, &attachments::never()))).unwrap();
        let (key, mut item) = queued(&b).remove(0);
        item.envelope = None;
        b.db.write::<_, DbError>(|t| t.put(&key, &item)).unwrap();
        a.import_bundle(&bundle(&first(&b))).unwrap();
        a.export_bundle().unwrap();
        assert_eq!((contact(&a).acks.len(), queued(&a).len()), (0, before), "nothing to confirm");
    }

    #[test]
    fn overtaking_letters_are_shown_in_the_order_they_were_written() {
        let (_dir, a, b) = friends("order-shown");
        for text in ["раз", "два", "три"] {
            b.send_text(1, text).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        let mut all = parse_bundle(&b.export_bundle().unwrap()).unwrap();
        all.retain(|r| r.kind == 1);
        all.reverse();
        a.import_bundle(&bundle(&all)).unwrap();
        assert_eq!(texts(&a), ["раз", "два", "три"]);
        let page = a.messages(1, 1).unwrap().into_iter().map(|m| m.body);
        assert_eq!(
            page.collect::<Vec<_>>(),
            ["раз", "три"].map(|t| m::Body::Text(t.into())),
            "what has just come, and what the list of chats shows"
        );
    }

    #[test]
    fn message_fails_on_time_without_any_network() {
        let (_dir, a, b) = friends("late");
        b.send_text(1, "никогда").unwrap();
        let (key, mut item) = queued(&b).remove(0);
        item.created_ms -= 15 * 86_400_000;
        b.db.write::<_, DbError>(|t| t.put(&key, &item)).unwrap();
        // An expired one does not leave as a file either, even if the hourly cleanup is still far off.
        carry(&b, &a);
        assert_eq!(b.messages(1, 1).unwrap()[0].status, MessageStatus::Failed);
        assert!(queued(&b).is_empty() && b.status().waiting == 0);
        assert!(texts(&a).is_empty());
    }
}
