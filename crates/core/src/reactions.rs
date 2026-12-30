//! §9.2: reactions. One per person and letter, the later one wins.

use crate::client::{Client, ClientError, Event, Mark, Result, now_ms};
use crate::content::{Body as Wire, Content, MessageId, is_emoji};
use crate::db::{Db, DbError, Tx};
use crate::identity::Fingerprint;
use crate::inbox::{After, SEEN_MS};
use crate::model::{self as m, Message, Outgoing, Payload, Reacted, Reaction, Reactions};
use crate::{groups, outbox};

/// What the clients offer. Any emoji may come over the network.
pub const USUAL: [&str; 24] = [
    "👍", "❤️", "😂", "😮", "😢", "🙏", "🔥", "🎉", "👏", "👎", "😍", "🤔", "😡", "🤝", "💯", "👀",
    "✅", "❌", "😎", "🥳", "😴", "🤯", "💔", "🌹",
];
/// This many reactions to letters we do not have are kept in one chat.
const MAX_LOST: usize = 64;
/// How far the sender's clock may run ahead.
pub(crate) const AHEAD_MS: u64 = 300_000;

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
    if let Some(row) = t.get::<Reactions>(&key)? {
        t.put(&key, &Reactions { lost: None, gone: false, ..row })?;
    }
    Ok(())
}

pub(crate) fn put(
    t: &mut Tx<'_>,
    chat: u32,
    to: &MessageId,
    new: Reaction,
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
    match row.all.iter_mut().find(|r| r.peer == new.peer) {
        Some(old) if (old.time_ms, old.id) >= (new.time_ms, new.id) => return Ok(()),
        Some(old) => *old = new,
        None => row.all.push(new),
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
    for r in row.all.into_iter().filter(|r| !r.emoji.is_empty()) {
        let mine = r.peer == *me;
        match out.iter_mut().find(|o| o.emoji == r.emoji) {
            Some(same) => (same.count, same.mine) = (same.count + 1, same.mine || mine),
            None => out.push(Reacted { emoji: r.emoji, count: 1, mine }),
        }
    }
    Ok(out)
}

/// The letter that a queued reaction of ours is about.
pub(crate) fn target_of(item: &Outgoing) -> Option<MessageId> {
    let Payload::Content { raw, .. } = &item.payload else { return None };
    let body = match Content::decode(raw).ok()?.body {
        Wire::Group { body, .. } => *body,
        body => body,
    };
    if let Wire::Reaction { to, .. } = body { Some(to) } else { None }
}

impl Client {
    /// Puts a reaction on a letter or, if `emoji` is empty, removes our own.
    pub fn react(&self, chat: u32, seq: u64, emoji: &str) -> Result<()> {
        if !emoji.is_empty() && !is_emoji(emoji) {
            return Err(ClientError::BadInput);
        }
        let mark = self.mark(chat)?;
        let mut after = After::default();
        let calls = self.db.write(|t| {
            let to = target(t, chat, seq)?;
            // The clock could have been set back, and a new reaction must still win over the previous one.
            let old =
                t.get::<Reactions>(&m::reactions(chat, &t.name(&to)?))?.unwrap_or_default().all;
            let old =
                old.iter().find(|r| r.peer == self.fingerprint()).map_or(0, |r| r.time_ms + 1);
            let mark = Mark { time_ms: mark.time_ms.max(old), ..mark };
            let emoji = emoji.to_owned();
            let mine = Reaction {
                peer: self.fingerprint(),
                emoji: emoji.clone(),
                time_ms: mark.time_ms,
                id: mark.id,
            };
            put(t, chat, &to, mine, &mut after)?;
            let calls = groups::readers(self, t, chat)?;
            for (contact, wrap) in &calls {
                after.gone.extend(outbox::cancel(self, t, *contact, |i| {
                    i.chat == chat && target_of(i) == Some(to)
                })?);
                let body = wrap(Wire::Reaction { to, emoji: emoji.clone() });
                self.enqueue_as(t, *contact, vec![body], &mark)?;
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
