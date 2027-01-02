//! §9.1: disappearing letters. The timer of a two-person chat can be changed by either of them, the timer of a group by
//! the leader.

use std::collections::HashSet;
use std::time::Duration;

use crate::client::{Client, ClientError, Event, Result, now_ms, now_secs};
use crate::content::{Body as Wire, TIMER};
use crate::db::{DbError, Tx};
use crate::inbox::After;
use crate::model::{
    self as m, Body, Channel, Contact, Download, Fading, Group, Message, MessageStatus, Outgoing,
    Reactions, Timer,
};
use crate::outbox::{self, GIVE_UP_MS};
use crate::{attachments, blocked, groups, reactions, stories};

/// A letter cannot be read in less, and the peer can set the timer too.
pub const MIN_SECONDS: u32 = 30;
/// The number does not grow by more than this at once: otherwise anyone could take the last one.
const MAX_JUMP: u32 = 256;
/// What clients offer: off, 5 minutes, an hour, a day, a week, 4 weeks.
pub const USUAL: [u32; 6] = [0, 300, 3600, 86_400, 604_800, 2_419_200];
const LOOK: Duration = Duration::from_secs(60);

impl Fading {
    /// Is it time to erase. An undelivered letter of ours waits: resends are built from it.
    pub(crate) fn over(self, msg: &Message, now: u64) -> bool {
        let going = matches!(msg.status, MessageStatus::Waiting | MessageStatus::Sent);
        let more = if msg.outgoing && going { GIVE_UP_MS } else { 0 };
        self.due().is_some_and(|due| now >= due.saturating_add(more))
    }

    /// Theirs, and it has not been on the screen. Seen anywhere but in its chat, it would not begin to disappear.
    pub fn unseen(self, msg: &Message) -> bool {
        !msg.outgoing && self.since.is_none()
    }

    /// When the letter will disappear. `None`: it has not been read yet.
    pub fn due(self) -> Option<u64> {
        self.since.map(|since| since.saturating_add(u64::from(self.seconds) * 1000))
    }
}

pub(crate) fn seconds(t: &Tx<'_>, chat: u32) -> Result<u32> {
    Ok(t.get::<Timer>(&m::timer(chat))?.map_or(0, |timer| timer.seconds))
}

fn floor(seconds: u32) -> u32 {
    if seconds == 0 { 0 } else { seconds.max(MIN_SECONDS) }
}

/// Puts a new letter into the history. `said` is the term the sender named: it can only shorten the term of the chat,
/// not cancel it.
pub(crate) fn keep(t: &mut Tx<'_>, chat: u32, msg: &Message, said: u32) -> Result<()> {
    let ours = seconds(t, chat)?;
    let seconds = floor(if said == 0 || ours == 0 { said.max(ours) } else { said.min(ours) });
    if seconds > 0 {
        let since = msg.outgoing.then_some(msg.time_ms);
        t.put(&m::fading(chat, msg.seq), &Fading { seconds, since })?;
    }
    // The same person may have given one id out twice: the previous letter keeps the name.
    let named = m::named(chat, &t.name(&msg.tag)?);
    if !t.has(&named)? {
        t.put(&named, &msg.seq)?;
    }
    t.put(&m::message(chat, msg.seq), msg)?;
    crate::reactions::found(t, chat, &msg.tag)
}

/// A letter of the chat as it will go over the network: with its term, if it has one.
pub(crate) fn wrap(t: &Tx<'_>, chat: u32, seq: u64) -> Result<impl Fn(Wire) -> Wire + use<>> {
    let fading = t.get::<Fading>(&m::fading(chat, seq))?;
    Ok(move |body| match fading {
        Some(Fading { seconds, .. }) => Wire::Fading { seconds, body: Box::new(body) },
        None => body,
    })
}

/// Whether some letters of the chat have not begun to age.
pub(crate) fn waits(client: &Client, chat: u32) -> Result<bool> {
    Ok(client.db.scan::<Fading>(&m::fading_in(chat))?.iter().any(|(_, f)| f.since.is_none()))
}

/// The chat was read, all but the letters in `later`: those of the other side that were `shown` start to age.
/// Files, once they can be opened. `true` — some have started.
pub(crate) fn read(
    t: &mut Tx<'_>,
    chat: u32,
    shown: &HashSet<u64>,
    later: &[Message],
) -> Result<bool> {
    let later: HashSet<u64> = later.iter().map(|msg| msg.seq).collect();
    let mut started = false;
    for (key, f) in t.scan::<Fading>(&m::fading_in(chat))? {
        let seq = m::seq_of(&key);
        if f.since.is_some() || later.contains(&seq) {
            continue;
        }
        let msg: Option<Message> = t.get(&m::message(chat, seq))?;
        let file = match msg.map(|msg| msg.body) {
            Some(Body::Media { blob, .. }) => t.get::<Download>(&m::download(blob))?,
            _ => None,
        };
        // By our own clock: that of the sender may be days behind.
        let comes = file.is_some_and(|d| now_ms().saturating_sub(d.created_ms) < GIVE_UP_MS);
        if shown.contains(&seq) && !comes {
            t.put(&key, &Fading { since: Some(now_ms()), ..f })?;
            started = true;
        }
    }
    Ok(started)
}

/// A letter has come that nobody has read yet. The number beside the name is saved by the caller.
pub(crate) fn unread(t: &mut Tx<'_>, chat: u32, seq: u64) -> Result<()> {
    Ok(t.put(&m::unread(chat, seq), &())?)
}

/// One unread letter less.
fn nobody_reads(t: &mut Tx<'_>, chat: u32, seq: u64) -> Result<()> {
    let key = m::unread(chat, seq);
    if !t.has(&key)? {
        return Ok(());
    }
    t.del(&key)?;
    if let Some(mut g) = Group::load(t, chat)? {
        g.unread = g.unread.saturating_sub(1);
        g.save(t)?;
    } else if let Some(mut c) = Contact::load(t, chat)? {
        c.unread = c.unread.saturating_sub(1);
        c.save(t)?;
    } else if let Some(mut c) = t.get::<Channel>(&m::channel(chat))? {
        c.unread = c.unread.saturating_sub(1);
        t.put(&m::channel(chat), &c)?;
    }
    Ok(())
}

/// Erases a letter and everything connected with it.
pub(crate) fn erase(t: &mut Tx<'_>, chat: u32, msg: &Message) -> Result<()> {
    nobody_reads(t, chat, msg.seq)?;
    crate::echoes::forget(t, chat, msg.post)?;
    if let Body::Media { blob, .. } = msg.body {
        attachments::forget(t, blob)?;
    }
    let name = t.name(&msg.tag)?;
    if t.get(&m::named(chat, &name))? == Some(msg.seq) {
        t.del(&m::named(chat, &name))?;
        // Reactions may still be on their way, and they are not to outlive the letter.
        let gone = Reactions { lost: Some(now_ms()), gone: true, ..Default::default() };
        t.put(&m::reactions(chat, &name), &gone)?;
    }
    if msg.outgoing && msg.status != MessageStatus::Delivered {
        // People it would have gone to as soon as we met them.
        for key in t.keys(&m::later_all())?.iter().filter(|key| m::seq_of(key) == msg.seq) {
            t.del(key)?;
        }
    }
    t.del(&m::fading(chat, msg.seq))?;
    Ok(t.del(&m::message(chat, msg.seq))?)
}

fn chat_of(key: &[u8]) -> Result<u32> {
    let chat = key.get(1..5).and_then(|c| c.try_into().ok()).map(u32::from_be_bytes);
    chat.ok_or(ClientError::Internal)
}

/// Terms that the disk has spoiled begin anew, those of their chats: one such would keep the letters of all the others, and
/// without a term its own would stay for ever.
fn mend(client: &Client) -> Result<()> {
    let chats = client.db.write(|t| {
        let mut chats = HashSet::new();
        for key in t.keys(&m::fading_all())? {
            if matches!(t.get::<Fading>(&key), Err(DbError::Damaged)) {
                let chat = chat_of(&key)?;
                let seconds = match seconds(t, chat)? {
                    0 => 86_400,
                    seconds => seconds,
                };
                t.put(&key, &Fading { seconds, since: Some(now_ms()) })?;
                chats.insert(chat);
            }
        }
        Ok::<_, ClientError>(chats)
    })?;
    // Neither the chat nor the list could be read.
    for chat in chats {
        client.emit(Event::Messages(chat));
        client.emit(Event::Contacts);
    }
    Ok(())
}

/// Erases everything overdue. Returns when the next term is up.
fn sweep(client: &Client) -> Result<Option<u64>> {
    let mut all = match client.db.scan::<Fading>(&m::fading_all()) {
        Err(DbError::Damaged) => {
            mend(client)?;
            client.db.scan(&m::fading_all())?
        }
        all => all?,
    };
    // Later than any term that has begun by the right clock.
    let now = now_ms();
    // The clock was ahead when the letter was read and has been put right: without this the letter would stay for as
    // long as the clock was wrong.
    let ahead = |f: &Fading| f.since.is_some_and(|since| since > now);
    if all.iter().any(|(_, f)| ahead(f)) {
        let mut chats = HashSet::new();
        client.db.write(|t| {
            for (key, f) in all.iter_mut().filter(|(_, f)| ahead(f)) {
                f.since = Some(now);
                if t.has(key)? {
                    t.put(key, f)?;
                    chats.insert(chat_of(key)?);
                }
            }
            Ok::<_, ClientError>(())
        })?;
        // Their countdown on the screen is wrong as well.
        chats.into_iter().for_each(|chat| client.emit(Event::Messages(chat)));
    }
    let (late, later): (Vec<_>, Vec<_>) =
        all.into_iter().partition(|(_, f)| f.due().is_some_and(|due| due <= now));
    if !late.is_empty() {
        let mut after = After::default();
        let done = client.db.write(|t| {
            let (mut chats, mut over) = (Vec::new(), Vec::new());
            for (key, f) in &late {
                let chat = chat_of(key)?;
                match t.get::<Message>(&m::message(chat, m::seq_of(key)))? {
                    Some(msg) if f.over(&msg, now) => over.push((chat, msg)),
                    Some(_) => continue,
                    None => t.del(key)?,
                }
                chats.push(chat);
            }
            // Those we have met lately could still get it, and anybody our reaction to it. The queue is read once for all.
            let going = |msg: &Message| msg.outgoing && msg.status != MessageStatus::Delivered;
            let letters: HashSet<u64> =
                over.iter().filter(|(_, msg)| going(msg)).map(|(_, msg)| msg.seq).collect();
            let targets: HashSet<_> = over.iter().map(|(chat, msg)| (*chat, msg.tag)).collect();
            let this = |i: &Outgoing| {
                i.message.is_some_and(|seq| letters.contains(&seq))
                    || reactions::target_of(i).is_some_and(|tag| targets.contains(&(i.chat, tag)))
            };
            for c in if over.is_empty() { Vec::new() } else { groups::everyone(t)? } {
                after.gone.extend(outbox::cancel(client, t, c.id, this)?);
            }
            for (chat, msg) in &over {
                erase(t, *chat, msg)?;
            }
            chats.dedup();
            after
                .events
                .extend(chats.into_iter().flat_map(|c| [Event::Messages(c), Event::Contacts]));
            Ok::<_, ClientError>(())
        });
        if let Err(e) = done {
            // Not erased yet, but not to be read any more either: an open chat has to look again.
            let chats: HashSet<u32> =
                late.iter().filter_map(|(key, _)| chat_of(key).ok()).collect();
            chats.into_iter().for_each(|chat| client.emit(Event::Messages(chat)));
            return Err(e);
        }
        after.done(client);
    }
    Ok(later.iter().filter_map(|(_, f)| f.due()).min())
}

pub(crate) async fn run(client: &Client) {
    loop {
        let next = sweep(client).unwrap_or(None).into_iter();
        let next = next
            .chain(stories::sweep(client).unwrap_or(None))
            .min()
            .map_or(LOOK, |due| Duration::from_millis(due.saturating_sub(now_ms())).min(LOOK));
        let _ = tokio::time::timeout(next, client.aging.notified()).await;
    }
}

/// A line in the chat: who turned on auto-deletion and for how long.
fn note(t: &mut Tx<'_>, chat: u32, seconds: u32, outgoing: bool) -> Result<()> {
    let seq = t.next(m::COUNTER)?;
    let line = Message::new(seq, now_ms(), Body::Timer(seconds), None);
    Ok(t.put(&m::message(chat, seq), &Message { outgoing, ..line })?)
}

impl Client {
    /// How many seconds after being read new letters of the chat disappear, 0 means they stay.
    pub fn timer(&self, chat: u32) -> Result<u32> {
        self.shown(chat)?;
        Ok(self.db.get::<Timer>(&m::timer(chat))?.map_or(0, |timer| timer.seconds))
    }

    /// Changes the term of new letters for everyone in the chat. In a group only the leader can do it.
    pub fn set_timer(&self, chat: u32, seconds: u32) -> Result<()> {
        if seconds != floor(seconds) {
            return Err(ClientError::BadInput);
        }
        if self.timer(chat)? == seconds {
            return Ok(());
        }
        if self.db.get::<Group>(&m::group(chat))?.is_some() {
            return self.set_group_timer(chat, seconds);
        }
        let gone = self.db.write(|t| {
            Contact::load(t, chat)?.ok_or(ClientError::NotFound)?;
            blocked::stop(t, chat)?;
            let old = t.get::<Timer>(&m::timer(chat))?.map_or(0, |timer| timer.number);
            // By the clock: a database that came back from an old copy must not give a number out twice.
            let number = old.checked_add(1).ok_or(ClientError::TooLarge)?.max(now_secs());
            t.put(&m::timer(chat), &Timer { number, seconds })?;
            note(t, chat, seconds, true)?;
            let gone = outbox::cancel(self, t, chat, |i| outbox::kind(i) == Some(TIMER))?;
            self.enqueue(t, chat, vec![Wire::Timer { number, seconds }])?;
            Ok::<_, ClientError>(gone)
        })?;
        After { gone, events: vec![Event::Messages(chat)], ..After::default() }.done(self);
        self.hurry([chat]);
        Ok(())
    }
}

/// Reminds the peer of our term, if such a letter is not already on the way.
fn remind(client: &Client, t: &mut Tx<'_>, chat: u32, ours: Option<Timer>) -> Result<()> {
    let (number, seconds) = ours.map_or((0, 0), |timer| (timer.number, timer.seconds));
    if groups::queued(client, t, chat, chat, TIMER)? {
        return Ok(());
    }
    client.enqueue(t, chat, vec![Wire::Timer { number, seconds }])
}

/// A letter came with a term different from ours: one of the two lost the database. We name ours, and whoever has the
/// newer one will correct the other.
pub(crate) fn compare(client: &Client, t: &mut Tx<'_>, chat: u32, said: u32) -> Result<()> {
    let ours = t.get::<Timer>(&m::timer(chat))?;
    if ours.as_ref().map_or(0, |timer| timer.seconds) == said {
        return Ok(());
    }
    remind(client, t, chat, ours)
}

/// The peer changed the term. A larger number is newer; with equal ones the shorter term applies: both arrive at the same
/// answer, no matter who names it and how many times.
pub(crate) fn told(
    client: &Client,
    t: &mut Tx<'_>,
    c: &Contact,
    (number, seconds): (u32, u32),
    after: &mut After,
) -> Result<()> {
    // There is no personal chat yet with a hidden member of a group: the term will come with the first letter.
    if c.hidden {
        return Ok(());
    }
    let ours = t.get::<Timer>(&m::timer(c.id))?;
    let (last, was) = ours.as_ref().map_or((0, 0), |timer| (timer.number, timer.seconds));
    let seconds = floor(seconds);
    // Zero is no timer at all, the longest one.
    let longer = seconds.wrapping_sub(1) > was.wrapping_sub(1);
    if number < last || number == last && longer {
        return remind(client, t, c.id, ours);
    }
    // Too far ahead: nobody could change the timer after such a number.
    if number > last.max(now_secs()).saturating_add(MAX_JUMP) {
        return Ok(());
    }
    t.put(&m::timer(c.id), &Timer { number, seconds })?;
    // Ours that is still on its way has lost, and while it is there `remind` would not name the one in force.
    after.gone.extend(outbox::cancel(client, t, c.id, |i| outbox::kind(i) == Some(TIMER))?);
    if seconds != was {
        note(t, c.id, seconds, false)?;
        after.events.push(Event::Messages(c.id));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
