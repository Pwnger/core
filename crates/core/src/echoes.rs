//! §13: views, reactions and pins of the posts of a channel. The owner gets and keeps sums alone: a reader says "one more view"
//! or "one more of this emoji", by a way of its own through Tor and at a random moment, and nothing in it can be tied to the
//! reader or to anything else they say.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use msgr_net::crypto::{Key, TAG, expand, open, random, seal};
use msgr_net::store::{MARKS, Request, Response};
use msgr_net::wire::{Reader, pad};

use crate::attachments::chunk_id;
use crate::channels::{self, head};
use crate::client::{Client, ClientError, Event, Result, now_ms};
use crate::db::{Db, Tx};
use crate::envelope::Queue;
use crate::model::{self as m, Channel, Echo, Echoed, KINDS, Message, Reacted, Tally};
use crate::network::{MAX_PAUSE, To};
use crate::reactions::{USUAL, line};

/// So many posts can be pinned at once.
pub(crate) const MAX_PINS: usize = 32;
const _: () = assert!(USUAL.len() == KINDS && KINDS < 256);
/// How many words of readers wait in memory for the next count, and how many are remembered so as not to count them twice.
const HEARD: usize = 4096;
/// Counts are written and signed anew once in so many pauses, whoever asks: a minute.
const COUNT: u32 = 4;
/// A word leaves at a random moment of so many pauses: ten minutes. Neither the moment a reader comes online nor the
/// moment they press anything can be read from it.
const LATER: u32 = 40;

pub type Once = [u8; 8];

/// What one reader says about one post.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Word {
    pub number: u32,
    /// The same when it is repeated because no answer came.
    pub once: Once,
    /// One more has seen it.
    pub seen: bool,
    /// The reaction before and after: a place in `USUAL` counted from one, zero is none.
    pub was: u8,
    pub now: u8,
}

fn key(read: &Key) -> Result<Key> {
    Ok(expand(&read[..], &[b"msgr/v1/channel/mark"])?)
}

/// `count[1] | (number[4] | once[8] | seen[1] | was[1] | now[1])… | zeros`, closed for those who have the link: Tor alone
/// would not hide it from a quantum computer.
pub fn seal_words(read: &Key, nonce: [u8; 12], words: &[Word]) -> Result<Vec<u8>> {
    let mut raw = vec![u8::try_from(words.len()).map_err(|_| ClientError::TooLarge)?];
    for w in words {
        raw.extend(w.number.to_be_bytes());
        raw.extend(w.once);
        raw.extend([w.seen.into(), w.was, w.now]);
    }
    Ok(seal(&*key(read)?, nonce, b"", pad(raw, MARKS - TAG)?)?)
}

pub fn open_words(read: &Key, nonce: [u8; 12], body: &[u8]) -> Result<Vec<Word>> {
    parse_words(&open(&*key(read)?, nonce, b"", body)?)
}

pub fn parse_words(raw: &[u8]) -> Result<Vec<Word>> {
    let mut r = Reader::new(raw);
    let count = r.u8()?;
    let mut all = Vec::with_capacity(count.into());
    for _ in 0..count {
        let (number, once) = (r.u32()?, r.array()?);
        let (seen, was, now) = (r.u8()?, r.u8()?, r.u8()?);
        if seen > 1 || usize::from(was.max(now)) > KINDS || seen == 0 && was == now {
            return Err(ClientError::BadInput);
        }
        all.push(Word { number, once, seen: seen == 1, was, now });
    }
    Ok(all)
}

/// As it is shown: 7, 999, 1k, 10.4k, 2M. Never more than there are.
pub fn brief(count: u32) -> String {
    let (unit, sign) = match count {
        0..1_000 => return count.to_string(),
        1_000..1_000_000 => (1_000, 'k'),
        _ => (1_000_000, 'M'),
    };
    let (whole, tenth) = (count / unit, count % unit / (unit / 10));
    if whole >= 100 || tenth == 0 {
        format!("{whole}{sign}")
    } else {
        format!("{whole}.{tenth}{sign}")
    }
}

/// What the readers get: no more exact than it is shown, or a big count would tell when one more has come.
pub(crate) fn rough(count: u32) -> u32 {
    match count {
        0..1_000 => count,
        1_000..100_000 => count - count % 100,
        100_000..1_000_000 => count - count % 1_000,
        1_000_000..100_000_000 => count - count % 100_000,
        _ => count - count % 1_000_000,
    }
}

impl Tally {
    fn change(&mut self, place: u8, by: fn(u32, u32) -> u32) {
        let place = usize::from(place).checked_sub(1).and_then(|at| self.kinds.get_mut(at));
        if let Some(count) = place {
            *count = by(*count, 1);
        }
    }

    fn add(&mut self, seen: bool, was: u8, now: u8) {
        self.views = self.views.saturating_add(seen.into());
        self.change(was, u32::saturating_sub);
        self.change(now, u32::saturating_add);
    }
}

// --- the owner ---

/// Words of readers that have not been counted yet.
#[derive(Default)]
pub(crate) struct Heard {
    words: Vec<(u32, Word)>,
    known: std::collections::VecDeque<Once>,
}

/// Somebody has said something about our posts. It is counted in memory: with the link anybody can come as often as they
/// like, and must not make us write to the disk each time. `None`: come later. Otherwise the head, as to anybody who comes
/// for news: from outside the one looks like the other.
pub(crate) fn hear(client: &Client, id: u32, nonce: [u8; 12], body: &[u8]) -> Option<Vec<u8>> {
    let c = client.db.get::<Channel>(&m::channel(id)).ok()??;
    let words = open_words(&c.read, nonce, body).ok()?;
    let mut live = client.live();
    let heard = &mut live.heard;
    // Here and not when they are written down: what we have confirmed counts, even if a new post comes in between. And what
    // does not count any more is not confirmed: its reader drops it after the next visit and says the rest again.
    let late = |w: &Word| !c.recent().contains(&w.number) && !heard.known.contains(&w.once);
    if words.iter().any(late) || heard.words.len() + words.len() > HEARD {
        return None;
    }
    for word in words {
        if heard.known.contains(&word.once) {
            continue;
        }
        if heard.known.len() >= HEARD {
            heard.known.pop_front();
        }
        heard.known.push_back(word.once);
        heard.words.push((id, word));
    }
    drop(live);
    client.heeds.notify_one();
    channels::page(client, id, 0)
}

/// Writes down what has been heard.
fn count(client: &Client) -> Result<()> {
    // They keep their place until they are on the disk: whatever comes meanwhile stands behind them.
    let words = client.live().heard.words.clone();
    if words.is_empty() {
        return Ok(());
    }
    let mut all: BTreeMap<u32, Vec<Word>> = BTreeMap::new();
    for (id, word) in &words {
        all.entry(*id).or_default().push(*word);
    }
    let done = client.db.write(|t| {
        for (id, words) in &all {
            let Some(mut c) = t.get::<Channel>(&m::channel(*id))? else { continue };
            let mut sums: BTreeMap<u32, Echo> = BTreeMap::new();
            for w in words {
                let echo = match sums.entry(w.number) {
                    std::collections::btree_map::Entry::Occupied(known) => known.into_mut(),
                    std::collections::btree_map::Entry::Vacant(new) => {
                        new.insert(t.get(&m::echo(*id, w.number))?.unwrap_or_default())
                    }
                };
                // Said before the owner turned reactions off, it is true when they are on again.
                echo.tally.add(w.seen, w.was, w.now);
            }
            for (number, echo) in &sums {
                t.put(&m::echo(*id, *number), echo)?;
            }
            if !sums.is_empty() {
                head(t, &mut c)?;
            }
        }
        Ok::<_, ClientError>(())
    });
    if done.is_ok() {
        client.live().heard.words.drain(..words.len());
        all.keys().for_each(|id| client.emit(Event::Messages(*id)));
    }
    done
}

/// The readers have been told that their words have arrived: the last minute is written down also when the program closes.
struct Closing<'a>(&'a Client);

impl Drop for Closing<'_> {
    fn drop(&mut self) {
        let _ = count(self.0);
    }
}

// --- the reader ---

impl Echo {
    /// What the owner has not heard from us yet: the former word if it is not known whether it has arrived, otherwise the
    /// reaction together with the view.
    fn next(&self, reactions: bool) -> Option<(Option<Once>, (bool, u8))> {
        if let Some((once, to)) = self.going {
            return Some((Some(once), to));
        }
        let to = (self.said.0, if reactions { self.said.1 } else { self.known.1 });
        (to != self.known).then_some((None, to))
    }
}

/// Whether anything can still be said about this post.
fn counted(c: &Channel, post: u32) -> bool {
    !c.broken && c.recent().contains(&post)
}

/// Takes what the owner says about a post, unless it is not clear whether our own word is in it already.
fn heed(client: &Client, echo: &mut Echo, tally: &Tally, reactions: bool, asked_ms: u64) -> bool {
    let counted = client.options.pause * COUNT + Duration::from_secs(1);
    // The clock may have been put back between the two.
    let since = asked_ms.min(now_ms()).saturating_sub(echo.told_ms);
    let fresh =
        echo.told_ms != 0 && u128::from(since) < counted.as_millis() && now_ms() >= echo.told_ms;
    if fresh || echo.going.is_some() {
        return false;
    }
    let (mut tally, mut counted) = (tally.clone(), echo.known);
    if !reactions {
        // The sums are not given out while they are off: the last ones stay until they are on again.
        (tally.kinds, counted.1) = (echo.tally.kinds, echo.counted.1);
    }
    let same = echo.tally == tally && echo.counted == counted;
    (echo.tally, echo.counted) = (tally, counted);
    !same
}

/// What the head of a channel says besides the log. Believed by its number, or if it came straight from the service: there is
/// nothing newer than that. Asked for at `asked_ms`: many posts may have been read since.
pub(crate) fn apply(
    client: &Client,
    id: u32,
    head: &channels::Head,
    (direct, asked_ms): (bool, u64),
) -> Result<()> {
    let changed = client.db.write(|t| {
        let Some(mut c) = t.get::<Channel>(&m::channel(id))? else { return Ok(false) };
        if c.broken || !direct && head.version <= c.version {
            return Ok(false);
        }
        let mut changed = c.reactions != head.reactions;
        let known = c.version == head.version;
        // To a new reader nothing has just been pinned.
        let new = std::mem::replace(&mut c.version, head.version) == 0;
        let now: std::collections::BTreeSet<u32> = head.pins.iter().copied().collect();
        let old: std::collections::BTreeSet<u32> = c.pins.iter().copied().collect();
        for number in old.symmetric_difference(&now) {
            changed = true;
            let echo = t.get::<Echo>(&m::echo(id, *number))?.unwrap_or_default();
            if !new && t.has(&m::message(id, echo.seq))? {
                line(t, id, echo.seq, now.contains(number), (false, None))?;
            }
        }
        (c.reactions, c.pins) = (head.reactions, head.pins.clone());
        // Most visits bring nothing new, and then nothing is written. After a backup of the owner two heads may have one number.
        if !known || changed {
            t.put(&m::channel(id), &c)?;
        }
        for (number, tally) in (head.first()..).zip(&head.tallies) {
            if let Some(mut echo) = t.get::<Echo>(&m::echo(id, number))?
                && heed(client, &mut echo, tally, c.reactions, asked_ms)
            {
                t.put(&m::echo(id, number), &echo)?;
                changed = true;
            }
        }
        Ok::<_, ClientError>(changed)
    })?;
    if changed {
        client.emit(Event::Contacts);
        client.emit(Event::Messages(id));
    }
    Ok(())
}

/// Which words wait: the views of a channel go together, every reaction alone, with the view of its own post. Somebody who has
/// just got the link and looks through fifty posts stands out, and what they think of one of them must not stand beside that.
type Errand = (u32, Option<u32>);

/// An owner who does not hand out the log does not hear either, and the visits have pauses that grow.
fn listens(client: &Client, c: &Channel) -> bool {
    !c.broken && client.live().peer(c.id).answered()
}

fn owed(client: &Client) -> Result<Vec<Errand>> {
    let mut all = Vec::new();
    for (_, c) in client.db.scan::<Channel>(&m::channels())? {
        if c.seed.is_some() || !listens(client, &c) {
            continue;
        }
        let mut views = false;
        for number in c.recent() {
            let Some(echo) = client.db.get::<Echo>(&m::echo(c.id, number))? else { continue };
            match echo.next(c.reactions) {
                Some((_, (_, now))) if now == echo.known.1 => views = true,
                Some(_) => all.push((c.id, Some(number))),
                None => {}
            }
        }
        if views {
            all.push((c.id, None));
        }
    }
    Ok(all)
}

type Said = (Word, (bool, u8));

/// The words of one errand and what will be known of us when they have arrived.
fn gather(t: &mut Tx<'_>, c: &Channel, only: Option<u32>) -> Result<Vec<Said>> {
    let mut words = Vec::new();
    for number in c.recent().filter(|n| only.is_none_or(|only| only == *n)) {
        let Some(echo) = t.get::<Echo>(&m::echo(c.id, number))? else { continue };
        let Some((once, to)) = echo.next(c.reactions) else { continue };
        let (was, now) = (echo.known.1, to.1);
        if (was == now) != only.is_none() {
            continue;
        }
        let (old, seen) = (once.is_some(), to.0 && !echo.known.0);
        let (was, now) = if was == now { (0, 0) } else { (was, now) };
        let word = Word { number, once: once.map_or_else(random, Ok)?, seen, was, now };
        words.push((old, echo, (word, to)));
    }
    // What is repeated goes as it went: with new ones beside it, it would tell that one person has come twice.
    let again = words.iter().any(|(old, ..)| *old);
    words.retain(|(old, ..)| *old == again);
    let mut out = Vec::new();
    for (_, mut echo, (word, to)) in words {
        // Before it goes: whether it has arrived may stay unknown, and it must not be counted twice.
        echo.going = Some((word.once, to));
        t.put(&m::echo(c.id, word.number), &echo)?;
        out.push((word, to));
    }
    Ok(out)
}

/// Says what waits under one errand.
async fn say(client: &Client, (id, only): Errand) -> Result<()> {
    // Another errand may have taken minutes since this one was looked up.
    let c = client.db.get::<Channel>(&m::channel(id))?.filter(|c| listens(client, c));
    let Some(c) = c else { return Ok(()) };
    let words = client.db.write(|t| gather(t, &c, only))?;
    if words.is_empty() {
        return Ok(());
    }
    let to = To::person(id, c.at, &Queue::new(c.read.clone()))?.once();
    let nonce = random()?;
    let all: Vec<Word> = words.iter().map(|(word, _)| *word).collect();
    let request = Request::Mark {
        id: chunk_id(&c.read, &c.at)?,
        nonce,
        body: seal_words(&c.read, nonce, &all)?,
    };
    let Ok(Response::Record(_)) = client.request(&to, &request, || ()).await else {
        return Err(ClientError::NoNetwork);
    };
    client.db.write(|t| words.iter().try_for_each(|(word, to)| arrived(t, id, word, *to)))?;
    // Where nothing can be changed or counted any more, only what has arrived is shown.
    client.emit(Event::Messages(id));
    Ok(())
}

/// The owner has this word. If the letter has been deleted meanwhile, nothing is left to remember.
fn arrived(t: &mut Tx<'_>, id: u32, word: &Word, to: (bool, u8)) -> Result<()> {
    let key = m::echo(id, word.number);
    let echo = t.get::<Echo>(&key)?.filter(|echo| echo.going == Some((word.once, to)));
    let Some(echo) = echo else { return Ok(()) };
    Ok(t.put(&key, &Echo { known: to, going: None, told_ms: now_ms(), ..echo })?)
}

fn later(client: &Client) -> Duration {
    let raw = random::<2>().map_or(u16::MAX / 2, u16::from_be_bytes);
    (client.options.pause * LATER).mul_f64(f64::from(raw) / f64::from(u16::MAX))
}

/// Counts what the readers of our channels say, and says our own words in those of others.
pub(crate) async fn run(client: &Client) {
    let counting = async {
        let _closing = Closing(client);
        loop {
            client.heeds.notified().await;
            while !client.live().heard.words.is_empty() {
                let _ = count(client);
                tokio::time::sleep(client.options.pause * COUNT).await;
            }
        }
    };
    let saying = async {
        let mut due: HashMap<Errand, Instant> = HashMap::new();
        loop {
            let (said, woken) = (client.said.notified(), client.wake.notified());
            let away = || !client.connected() || client.alone();
            if away() {
                // The moment is drawn anew after coming online. Nobody nearby carries these words: they would see them.
                due.clear();
                client.rest(woken, MAX_PAUSE).await;
                continue;
            }
            let (mut next, all) = (MAX_PAUSE, owed(client).unwrap_or_default());
            due.retain(|errand, _| all.contains(errand));
            for errand in all {
                let at = *due.entry(errand).or_insert_with(|| Instant::now() + later(client));
                let wait = at.saturating_duration_since(Instant::now());
                if wait.is_zero() {
                    // It did not get through: it is owed still and gets another moment. So does what came due meanwhile: right
                    // behind it, both would be known to come from one person.
                    let _ = say(client, errand).await;
                    due.retain(|_, at| *at > Instant::now());
                    next = Duration::ZERO;
                }
                next = next.min(wait);
            }
            // Gone offline and back before that moment, we would not know it. Whatever else wakes us is no reason to look
            // through all posts.
            tokio::select! {
                () = client.rest(said, next) => {}
                () = client.until(away) => {}
            }
        }
    };
    tokio::join!(counting, saying);
}

// --- for the programs ---

/// The numbers under a post.
pub(crate) fn of(db: &Db, c: &Channel, msg: &mut Message) -> Result<()> {
    let Some(echo) = db.get::<Echo>(&m::echo(c.id, msg.post))? else { return Ok(()) };
    let live = counted(c, msg.post);
    // Its sums have never come to us, so there is nothing to show.
    let nothing = echo.tally == Tally::default() && echo.known == (false, 0);
    if c.seed.is_none() && !live && nothing {
        return Ok(());
    }
    // What has not been said in time is not in the sum and never will be.
    let said = if live { echo.said } else { echo.known };
    let ours = |all: u32, counted: bool, now: bool| {
        all.saturating_sub(counted.into()).saturating_add(now.into())
    };
    let views = ours(echo.tally.views, echo.counted.0, said.0);
    msg.echo = Some(Echoed { views, open: c.reactions && live });
    if !c.reactions {
        return Ok(());
    }
    for ((place, emoji), all) in (1..).zip(USUAL).zip(echo.tally.kinds) {
        let mine = said.1 == place;
        let count = ours(all, echo.counted.1 == place, mine) as usize;
        if count > 0 {
            msg.reactions.push(Reacted { emoji: emoji.into(), count, mine });
        }
    }
    msg.reactions.sort_by_key(|r| std::cmp::Reverse(r.count));
    Ok(())
}

/// These posts are on the screen. Of our own channel we say nothing.
pub(crate) fn seen(client: &Client, chat: u32, seqs: &[u64]) -> Result<()> {
    let c = client.db.get::<Channel>(&m::channel(chat))?.filter(|c| c.seed.is_none());
    let Some(c) = c else { return Ok(()) };
    let mut new = Vec::new();
    for seq in seqs {
        let msg = client.db.get::<Message>(&m::message(chat, *seq))?;
        let Some(msg) = msg.filter(|msg| counted(&c, msg.post)) else { continue };
        let key = m::echo(chat, msg.post);
        if client.db.get::<Echo>(&key)?.is_some_and(|echo| !echo.said.0) {
            new.push(key);
        }
    }
    if new.is_empty() {
        return Ok(());
    }
    client.db.write(|t| {
        for key in &new {
            if let Some(mut echo) = t.get::<Echo>(key)? {
                echo.said.0 = true;
                t.put(key, &echo)?;
            }
        }
        Ok::<_, ClientError>(())
    })?;
    client.said.notify_one();
    client.emit(Event::Messages(chat));
    Ok(())
}

/// The letter of a post is being deleted. Whoever reads the channel keeps an empty echo: a pinned post would come again. From
/// our own channel it is no longer pinned, or nobody could ever take it off.
pub(crate) fn forget(t: &mut Tx<'_>, chat: u32, post: u32) -> Result<()> {
    let Some(mut c) = t.get::<Channel>(&m::channel(chat))?.filter(|_| post != 0) else {
        return Ok(());
    };
    if c.seed.is_none() {
        // What came ahead of the others is still to be compared with the one that stands there.
        let ahead = t.get::<Echo>(&m::echo(chat, post))?.and_then(|echo| echo.ahead);
        return Ok(t.put(&m::echo(chat, post), &Echo { ahead, ..Echo::default() })?);
    }
    if let Ok(at) = c.pins.binary_search(&post) {
        c.pins.remove(at);
        head(t, &mut c)?;
    }
    Ok(())
}

/// Our reaction to a post.
pub(crate) fn react(t: &mut Tx<'_>, mut c: Channel, seq: u64, emoji: &str) -> Result<()> {
    let place = match USUAL.iter().position(|usual| *usual == emoji) {
        _ if emoji.is_empty() => 0,
        Some(at) => at as u8 + 1,
        None => return Err(ClientError::BadInput),
    };
    let post = t.get::<Message>(&m::message(c.id, seq))?.ok_or(ClientError::NotFound)?.post;
    if !c.reactions || !counted(&c, post) {
        return Err(ClientError::NotFound);
    }
    let mut echo = t.get::<Echo>(&m::echo(c.id, post))?.ok_or(ClientError::NotFound)?;
    let was = std::mem::replace(&mut echo.said.1, place);
    if c.seed.is_some() {
        echo.tally.add(false, was, place);
        (echo.known, echo.counted) = (echo.said, echo.said);
    } else {
        // Whoever has an opinion has seen it.
        echo.said.0 = true;
    }
    t.put(&m::echo(c.id, post), &echo)?;
    if c.seed.is_some() { head(t, &mut c) } else { Ok(()) }
}

/// Pins a post of our channel or takes it off.
pub(crate) fn pin(t: &mut Tx<'_>, mut c: Channel, seq: u64, on: bool) -> Result<()> {
    if c.seed.is_none() {
        return Err(ClientError::ReadOnly);
    }
    let post = t.get::<Message>(&m::message(c.id, seq))?.ok_or(ClientError::NotFound)?.post;
    if post == 0 {
        return Err(ClientError::NotFound);
    }
    match c.pins.binary_search(&post) {
        Ok(at) if !on => drop(c.pins.remove(at)),
        Err(_) if on && c.pins.len() >= MAX_PINS => return Err(ClientError::TooMany),
        Err(at) if on => c.pins.insert(at, post),
        _ => return Ok(()),
    }
    line(t, c.id, seq, on, (true, None))?;
    head(t, &mut c)
}

impl Client {
    /// Whether the readers of our channel may react to its posts.
    pub fn set_channel_reactions(&self, id: u32, on: bool) -> Result<()> {
        self.shown(id)?;
        self.db.write(|t| {
            let c = t.get::<Channel>(&m::channel(id))?.ok_or(ClientError::NotFound)?;
            if c.seed.is_none() {
                return Err(ClientError::ReadOnly);
            }
            head(t, &mut Channel { reactions: on, ..c })
        })?;
        self.emit(Event::Contacts);
        self.emit(Event::Messages(id));
        Ok(())
    }
}

#[cfg(test)]
mod tests;
