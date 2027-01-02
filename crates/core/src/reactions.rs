//! §9.2: reactions, §9.6: ticks in a list and §9.7: pinned letters. One of each per person and letter, the later one wins.

use crate::client::{Client, ClientError, Event, Mark, Result, member_name, now_ms};
use crate::content::{Body as Wire, Content, MAX_POINTS, MessageId, is_emoji};
use crate::db::{Db, DbError, Name, Tx};
use crate::identity::Fingerprint;
use crate::inbox::{After, SEEN_MS};
use crate::model::{
    self as m, Body, Channel, Echo, Fading, Group, Message, Outgoing, Payload, Reacted, Reaction,
    Reactions, Said, Ticked,
};
use crate::{blocked, echoes, fading, groups, outbox};

/// What the clients offer. Any emoji may come over the network.
pub const USUAL: [&str; 24] = [
    "👍", "❤️", "😂", "😮", "😢", "🙏", "🔥", "🎉", "👏", "👎", "😍", "🤔", "😡", "🤝", "💯", "👀",
    "✅", "❌", "😎", "🥳", "😴", "🤯", "💔", "🌹",
];
/// This many reactions to letters we do not have are kept in one chat.
const MAX_LOST: usize = 64;
/// How far the sender's clock may run ahead: 2^20 s, as for the lists of groups.
const AHEAD_MS: u64 = 1000 << 20;
/// What a time further ahead is replaced by, counted from now.
const CUT_MS: u64 = 300_000;

/// The time to keep for what somebody `said`. The order is set by the sender's clock, but nothing could beat a time from the
/// far future. A person competes only with themselves, and theirs is cut. Pins of all people compete, and with a time cut
/// here nobody could take off what was pinned by a clock that is ahead.
pub(crate) fn timely(said: &Said, time_ms: u64, now: u64) -> Option<u64> {
    let far = time_ms > now + AHEAD_MS;
    match said {
        _ if !far => Some(time_ms),
        Said::Pin(_) => None,
        _ => Some(now + CUT_MS),
    }
}

/// A smile does not take the place of ticks.
fn alike(one: &Said, other: &Said) -> bool {
    std::mem::discriminant(one) == std::mem::discriminant(other)
}

/// The tag of a letter that gets a reaction or a reply.
pub(crate) fn target(t: &Tx<'_>, chat: u32, seq: u64) -> Result<MessageId> {
    let msg: Option<Message> = t.get(&m::message(chat, seq))?;
    let tag = msg.filter(|msg| msg.body.is_letter()).ok_or(ClientError::NotFound)?.tag;
    // Channel posts have no name: a reader has nobody to answer there.
    if t.get(&m::named(chat, &t.name(&tag)?))? != Some(seq) {
        return Err(ClientError::NotFound);
    }
    Ok(tag)
}

/// The letter has come: the reactions that overtook it are no longer extra.
pub(crate) fn found(t: &mut Tx<'_>, chat: u32, tag: &MessageId) -> Result<()> {
    let key = m::reactions(chat, &t.name(tag)?);
    if let Some(mut row) = t.get::<Reactions>(&key)? {
        // Their author may have been blocked meanwhile, and nobody has seen them yet.
        let blocked = blocked::all(t)?;
        row.all.retain(|r| row.lost.is_none() || !blocked.contains(&r.peer));
        if let Some((peer, true)) = pin(&row) {
            note(t, chat, &t.name(tag)?, &peer, (true, false))?;
        }
        t.put(&key, &Reactions { lost: None, gone: false, ..row })?;
    }
    Ok(())
}

/// Who pinned the letter or took it off last.
fn pin(row: &Reactions) -> Option<(Fingerprint, bool)> {
    let pins = row.all.iter().filter_map(|r| match r.said {
        Said::Pin(on) => Some((r.time_ms, r.id, r.peer, on)),
        _ => None,
    });
    pins.max_by_key(|(time, id, peer, _)| (*time, *id, *peer)).map(|(_, _, peer, on)| (peer, on))
}

/// A line in the chat: who has pinned a letter or taken it off. It disappears like the letters of the chat, and one that says
/// the same person changed their mind takes the place of the previous.
fn note(
    t: &mut Tx<'_>,
    chat: u32,
    name: &Name,
    peer: &Fingerprint,
    (on, mine): (bool, bool),
) -> Result<()> {
    let Some(seq) = t.get(&m::named(chat, name))? else { return Ok(()) };
    let group = t.get::<Group>(&m::group(chat))?.filter(|_| !mine);
    let from =
        group.map(|g| (*peer, g.member(peer).map(|e| member_name(&e.name)).unwrap_or_default()));
    line(t, chat, seq, on, (mine, from))
}

/// The same for a letter that is here.
pub(crate) fn line(
    t: &mut Tx<'_>,
    chat: u32,
    seq: u64,
    on: bool,
    (mine, from): (bool, Option<(Fingerprint, String)>),
) -> Result<()> {
    let at = t.next(m::COUNTER)?;
    let now = now_ms();
    if let Some(key) = t.keys(&m::messages(chat))?.last()
        && let Some(last) = t.get::<Message>(key)?
        && matches!(last.body, Body::Pinned { seq: same, .. } if same == seq)
        && (last.outgoing, last.from.as_ref().map(|f| f.0)) == (mine, from.as_ref().map(|f| f.0))
    {
        fading::erase(t, chat, &last)?;
    }
    let seconds = fading::seconds(t, chat)?;
    if seconds > 0 {
        t.put(&m::fading(chat, at), &Fading { seconds, since: Some(now) })?;
    }
    let line = Message::new(at, now, Body::Pinned { seq, on }, None);
    Ok(t.put(&m::message(chat, at), &Message { outgoing: mine, from, ..line })?)
}

pub(crate) fn put(
    t: &mut Tx<'_>,
    chat: u32,
    to: &MessageId,
    new: Reaction,
    mine: bool,
    after: &mut After,
) -> Result<()> {
    let name = t.name(to)?;
    let key = m::reactions(chat, &name);
    let here = t.has(&m::named(chat, &name))?;
    let row = t.get::<Reactions>(&key)?;
    if row.as_ref().is_some_and(|row| row.gone) {
        return Ok(());
    }
    if row.is_none() && !here {
        let lost = t.scan::<Reactions>(&m::reactions_in(chat))?;
        // Each has places of their own, or one could crowd out the reactions of all the others.
        let theirs = |r: &Reactions| r.lost.is_some() && r.all.iter().any(|r| r.peer == new.peer);
        if lost.iter().filter(|(_, r)| theirs(r)).count() >= MAX_LOST {
            return Ok(());
        }
    }
    let mut row = row.unwrap_or_default();
    row.lost = if here { None } else { row.lost.or(Some(now_ms())) };
    let was = pin(&row).is_some_and(|(_, on)| on);
    match row.all.iter_mut().find(|r| r.peer == new.peer && alike(&r.said, &new.said)) {
        Some(old) if (old.time_ms, old.id) >= (new.time_ms, new.id) => return Ok(()),
        Some(old) => *old = new,
        None => row.all.push(new),
    }
    if let Some((peer, on)) = pin(&row).filter(|(_, on)| *on != was) {
        note(t, chat, &name, &peer, (on, mine))?;
    }
    t.put(&key, &row)?;
    after.events.push(Event::Messages(chat));
    Ok(())
}

/// Letters that the reactions never saw arrive.
pub(crate) fn forget_old(client: &Client) -> Result<()> {
    // As long as a letter itself may wait for the list of its group.
    let limit = now_ms().saturating_sub(SEEN_MS);
    let gone = |r: &Reactions| r.lost.is_some_and(|since| since < limit);
    let all = client.db.scan::<Reactions>(&m::reactions_all())?;
    let late: Vec<_> = all.into_iter().filter(|(_, r)| gone(r)).map(|(key, _)| key).collect();
    if late.is_empty() {
        return Ok(());
    }
    Ok(client.db.write::<_, DbError>(|t| {
        for key in late {
            // The letter may have come this very moment.
            if t.get::<Reactions>(&key)?.is_some_and(|r| gone(&r)) {
                t.del(&key)?;
            }
        }
        Ok(())
    })?)
}

/// Equal ones together, in the order in which they appeared.
pub(crate) fn of(db: &Db, chat: u32, tag: &MessageId, me: &Fingerprint) -> Result<Vec<Reacted>> {
    let row = db.get::<Reactions>(&m::reactions(chat, &db.name(tag)?))?.unwrap_or_default();
    let mut out: Vec<Reacted> = Vec::new();
    for r in row.all {
        let (Said::Smile(emoji), mine) = (r.said, r.peer == *me) else { continue };
        match out.iter_mut().find(|o| o.emoji == emoji) {
            Some(same) => (same.count, same.mine) = (same.count + 1, same.mine || mine),
            None if emoji.is_empty() => {}
            None => out.push(Reacted { emoji, count: 1, mine }),
        }
    }
    Ok(out)
}

/// Who has ticked which of these points, under the names of the group. `Client::name_authors` puts ours in their place.
pub(crate) fn ticks(
    db: &Db,
    chat: u32,
    tag: &MessageId,
    points: usize,
    me: &Fingerprint,
) -> Result<Vec<Ticked>> {
    let row = db.get::<Reactions>(&m::reactions(chat, &db.name(tag)?))?.unwrap_or_default();
    // Somebody may tick what is not there.
    let there = u32::MAX.checked_shr((MAX_POINTS - points.min(MAX_POINTS)) as u32).unwrap_or(0);
    let group = db.get::<Group>(&m::group(chat))?;
    let mut all = row.all;
    all.sort_by_key(|r| r.time_ms);
    let ticked = |r: Reaction| {
        let Said::Ticks(marks) = r.said else { return None };
        let (peer, mine, marks) = (r.peer, r.peer == *me, marks & there);
        let entry = group.as_ref().filter(|_| !mine).and_then(|g| g.member(&peer));
        let name = entry.map(|e| member_name(&e.name)).unwrap_or_default();
        (marks != 0).then_some(Ticked { peer, mine, name, contact: None, marks })
    };
    Ok(all.into_iter().filter_map(ticked).collect())
}

/// What is put on which letter, if that is what was sent.
pub(crate) fn said(body: Wire) -> Option<(MessageId, Said)> {
    match body {
        Wire::Reaction { to, emoji } => Some((to, Said::Smile(emoji))),
        Wire::Ticks { to, marks } => Some((to, Said::Ticks(marks))),
        Wire::Pin { to, on } => Some((to, Said::Pin(on))),
        _ => None,
    }
}

fn queued(item: &Outgoing) -> Option<(MessageId, Said)> {
    let Payload::Content { raw, .. } = &item.payload else { return None };
    said(match Content::decode(raw).ok()?.body {
        Wire::Group { body, .. } => *body,
        body => body,
    })
}

/// The letter that a queued reaction of ours is about.
pub(crate) fn target_of(item: &Outgoing) -> Option<MessageId> {
    queued(item).map(|(to, _)| to)
}

impl Client {
    /// Puts a reaction on a letter or, if `emoji` is empty, removes our own.
    pub fn react(&self, chat: u32, seq: u64, emoji: &str) -> Result<()> {
        if !emoji.is_empty() && !is_emoji(emoji) {
            return Err(ClientError::BadInput);
        }
        if self.on_post(chat, |t, c| echoes::react(t, c, seq, emoji))? {
            return Ok(());
        }
        self.say(chat, seq, |_, _| Ok(Said::Smile(emoji.to_owned())))
    }

    /// Ticks a point of a list, or takes our own tick away. Nobody can touch those of others.
    pub fn tick(&self, chat: u32, seq: u64, point: usize, on: bool) -> Result<()> {
        self.say(chat, seq, |body, before| {
            let Body::List(list) = body else { return Err(ClientError::NotFound) };
            let bit = u32::try_from(point).ok().and_then(|p| 1u32.checked_shl(p));
            let bit = bit.filter(|_| point < list.points.len()).ok_or(ClientError::BadInput)?;
            let marks = before
                .iter()
                .find_map(|said| if let Said::Ticks(m) = said { Some(*m) } else { None });
            let marks = marks.unwrap_or_default();
            Ok(Said::Ticks(if on { marks | bit } else { marks & !bit }))
        })
    }

    /// Pins a letter to the top of the chat for everybody, or takes it off, whoever pinned it.
    pub fn pin_letter(&self, chat: u32, seq: u64, on: bool) -> Result<()> {
        if self.on_post(chat, |t, c| echoes::pin(t, c, seq, on))? {
            return Ok(());
        }
        self.say(chat, seq, |_, _| Ok(Said::Pin(on)))
    }

    /// In a channel nobody knows who says something of a post. `false`: this is not one.
    fn on_post(
        &self,
        chat: u32,
        what: impl FnOnce(&mut Tx<'_>, Channel) -> Result<()>,
    ) -> Result<bool> {
        if !self.db.has(&m::channel(chat))? {
            return Ok(false);
        }
        self.shown(chat)?;
        self.db.write(|t| {
            what(t, t.get::<Channel>(&m::channel(chat))?.ok_or(ClientError::NotFound)?)
        })?;
        self.said.notify_one();
        self.emit(Event::Messages(chat));
        Ok(true)
    }

    /// The pinned letters of a chat in the order they came.
    // shortcut: every reaction of the chat is read; a record of its own, once chats have tens of thousands of them.
    pub fn pinned(&self, chat: u32) -> Result<Vec<Message>> {
        self.shown(chat)?;
        let mut seqs = Vec::new();
        for post in self.db.get::<Channel>(&m::channel(chat))?.map(|c| c.pins).unwrap_or_default() {
            seqs.extend(self.db.get::<Echo>(&m::echo(chat, post))?.map(|echo| echo.seq));
        }
        for (key, row) in self.db.scan::<Reactions>(&m::reactions_in(chat))? {
            if row.lost.is_none() && !row.gone && pin(&row).is_some_and(|(_, on)| on) {
                seqs.extend(self.db.get::<u64>(&m::named(chat, &m::name_of(&key)))?);
            }
        }
        let mut all = self.letters(chat, seqs)?;
        for msg in &mut all {
            if msg.fading.is_some_and(|f| f.unseen(msg)) {
                (msg.body, msg.translation) = (Body::Text("…".into()), None);
            }
        }
        self.name_authors(&mut all)?;
        Ok(all)
    }

    /// `what` gets the letter and all that we have put on it so far.
    fn say(
        &self,
        chat: u32,
        seq: u64,
        what: impl FnOnce(&Body, &[Said]) -> Result<Said>,
    ) -> Result<()> {
        let mark = self.mark(chat)?;
        let mut after = After::default();
        let calls = self.db.write(|t| {
            blocked::stop(t, chat)?;
            let to = target(t, chat, seq)?;
            let msg: Message = t.get(&m::message(chat, seq))?.ok_or(ClientError::NotFound)?;
            let peer = self.fingerprint();
            let old =
                t.get::<Reactions>(&m::reactions(chat, &t.name(&to)?))?.unwrap_or_default().all;
            let ours = old.iter().filter(|r| r.peer == peer).map(|r| r.said.clone());
            let said = what(&msg.body, &ours.collect::<Vec<_>>())?;
            // The clock could have been set back, and a new one must still win over the previous. A letter is pinned or not
            // for everybody, so a pin comes after those of the others too.
            let rival = |r: &&Reaction| {
                alike(&r.said, &said) && (r.peer == peer || matches!(said, Said::Pin(_)))
            };
            let last = old.iter().filter(rival).map(|r| r.time_ms + 1).max().unwrap_or_default();
            let mark = Mark { time_ms: mark.time_ms.max(last), ..mark };
            let mine = Reaction { peer, said: said.clone(), time_ms: mark.time_ms, id: mark.id };
            put(t, chat, &to, mine, true, &mut after)?;
            let calls = groups::readers(self, t, chat)?;
            for (contact, wrap) in &calls {
                after.gone.extend(outbox::cancel(self, t, *contact, |i| {
                    i.chat == chat && queued(i).is_some_and(|q| q.0 == to && alike(&q.1, &said))
                })?);
                let body = match said.clone() {
                    Said::Smile(emoji) => Wire::Reaction { to, emoji },
                    Said::Ticks(marks) => Wire::Ticks { to, marks },
                    Said::Pin(on) => Wire::Pin { to, on },
                };
                self.enqueue_as(t, *contact, vec![wrap(body)], &mark)?;
            }
            Ok::<Vec<u32>, ClientError>(calls.into_iter().map(|(contact, _)| contact).collect())
        })?;
        after.done(self);
        self.hurry(calls);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
