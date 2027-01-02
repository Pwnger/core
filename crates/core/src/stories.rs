//! §15: stories. A photo or a video for one day. It lies encrypted once in the mailbox of its author, and everybody who was
//! chosen when it was published has the same key. Nothing is loaded until the person opens it.

use std::collections::HashSet;
use std::time::Duration;

use futures_util::future::join_all;
use msgr_net::crypto::random;
use msgr_net::net::Onion;
use msgr_net::store::{Born, Request, Response};

use crate::attachments::{self, File, MAX_SEARCH_MS, PARALLEL, search_pause};
use crate::client::{Client, ClientError, Event, Mark, Result, now_ms};
use crate::content::{Body as Wire, Content, Media, MessageId, STORY, is_emoji};
use crate::db::{DbError, Tx};
use crate::files::{self, Blob};
use crate::identity::Fingerprint;
use crate::inbox::After;
use crate::model::{
    self as m, About, Attached, Body, Contact, Corner, Download, Draft, Kind, Leaving, Mailbox,
    Outgoing, Payload, Scene, Settings, Stage, Story, Tale,
};
use crate::network::To;

use crate::styled::Styled;
use crate::{audience, groups, outbox};

pub const DAY_MS: u64 = 86_400_000;
/// Where a recording for a story waits like a draft of a chat: chats are counted from one.
pub const OURS: u32 = 0;
pub const MAX_STORY: usize = 8 << 20;
/// A minute, and what an encoder adds to it.
pub const MAX_MS: u32 = 61_000;
/// Of one person at a time.
pub const MAX_ALIVE: usize = 30;
/// So long we wait for our mailbox before we tell about a story that it does not have.
const ALONE_MS: u64 = if cfg!(test) { 1_000 } else { 120_000 };
const PAUSE: Duration = Duration::from_secs(60);

/// A view is told of after 20–100 s. It goes to the same mailbox the story has just come from, and at once it would say
/// which of the writers has looked at it. Counted from the usual pause of 15 s, for it is short on a test stand.
fn linger(pause: Duration) -> Result<u64> {
    let unit = u64::try_from(pause.as_millis()).unwrap_or(u64::MAX / 16);
    let spread = u64::from(u32::from_be_bytes(random()?)) % (unit * 16 / 3).max(1);
    Ok(unit * 4 / 3 + spread)
}

/// A story of ours, for the screen.
pub struct Mine {
    pub seq: u64,
    pub kind: Kind,
    pub blob: u64,
    pub time_ms: u64,
    /// How many people it was sent to.
    pub people: usize,
    /// Who has seen it and when, the last one first.
    pub seen: Vec<(u32, u64)>,
    /// How many of its chunks lie in our mailbox. `None`: we have no mailbox, and it is taken from us.
    pub placed: Option<(usize, usize)>,
    /// People know about it.
    pub told: bool,
}

/// A story of a contact, for the screen.
#[derive(Clone)]
pub struct Theirs {
    pub contact: u32,
    pub id: MessageId,
    pub kind: Kind,
    pub size: u32,
    pub time_ms: u64,
    pub seen: bool,
    pub state: Loaded,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Loaded {
    /// Nobody has asked for it.
    No,
    Comes {
        here: usize,
        all: usize,
    },
    /// Neither the mailbox nor the author has it now.
    Failed,
    Ready(u64),
}

fn over(time_ms: u64, now: u64) -> bool {
    now >= time_ms.saturating_add(DAY_MS)
}

impl Story {
    fn lies_in(&self, mailbox: Option<&Mailbox>) -> bool {
        mailbox.is_some() && self.lies.last() == mailbox && self.file.left.is_empty()
    }
}

fn change(t: &mut Tx<'_>, seq: u64, f: impl FnOnce(&mut Story)) -> Result<()> {
    if let Some(mut s) = t.get::<Story>(&m::story(seq))? {
        f(&mut s);
        t.put(&m::story(seq), &s)?;
    }
    Ok(())
}

// --- ours ---

/// Who was to see a story at the moment the person decided to publish it. It says nothing about who they are: hidden ones
/// are among them.
pub struct Readers(HashSet<Fingerprint>);

impl Client {
    /// To be asked when the person presses the button. Preparing a video takes minutes, and what they choose meanwhile for
    /// the next story must not show this one to more people.
    pub fn who_sees(&self) -> Result<Readers> {
        let now = self.db.write(|t| Ok::<_, ClientError>(audience::readers(t)?.0))?;
        // Not by their numbers: the same person may get another one meanwhile.
        Ok(Readers(now.into_iter().filter_map(|c| c.peer).collect()))
    }

    /// Publishes a photo or a video of up to a minute that already lies in the database as a loose file.
    pub fn publish_story(&self, file: &Attached) -> Result<()> {
        self.publish_made(file, None, &self.who_sees()?)
    }

    /// A photo that is ready, see `media::prepare_photo`.
    pub fn publish_photo(&self, photo: &[u8], kind: Kind, to: &Readers) -> Result<()> {
        let blob = self.new_file()?;
        let file = Attached { kind, blob, name: String::new(), once: false };
        let sent =
            self.write_file(blob, 0, photo).and_then(|()| self.publish_made(&file, None, to));
        if sent.is_err() {
            self.drop_file(blob)?;
        }
        sent
    }

    /// The same. `of` is the recording it was made of, if that waits in the draft: it goes together with the draft.
    pub fn publish_made(&self, file: &Attached, of: Option<u64>, to: &Readers) -> Result<()> {
        self.publish_all(std::slice::from_ref(file), of, to)
    }

    /// A long video as several stories, all of them or none.
    pub fn publish_all(&self, files: &[Attached], of: Option<u64>, to: &Readers) -> Result<()> {
        let mut ready = Vec::new();
        for file in files {
            let ms = match file.kind {
                Kind::Photo { .. } => 0,
                Kind::Video { ms, .. } | Kind::Circle { ms } => ms,
                _ => return Err(ClientError::BadInput),
            };
            if ms > MAX_MS || file.once {
                return Err(ClientError::BadInput);
            }
            let whole = self.hashed(file.blob, file.kind)?;
            if whole.size as usize > MAX_STORY {
                return Err(ClientError::TooLarge);
            }
            ready.push((file, whole));
        }
        let (shelf, many) = (self.shelf()?, ready.len());
        self.db.write(|t| {
            let now = now_ms();
            let all = t.scan::<Story>(&m::stories())?;
            let alive = all.iter().filter(|(_, s)| !over(s.time_ms, now)).count();
            if alive + ready.len() > MAX_ALIVE {
                return Err(ClientError::TooMany);
            }
            let (mut now, why) = audience::readers(t)?;
            now.retain(|c| c.peer.is_some_and(|peer| to.0.contains(&peer)));
            let now: Vec<u32> = now.into_iter().map(|c| c.id).collect();
            let people = groups::everyone(t)?;
            // If only hidden ones would see it, that must not be noticed.
            if now.iter().all(|id| audience::shown(&people, &why, &shelf, *id).is_none()) {
                return Err(ClientError::NoReaders);
            }
            // Here and together: the hashing took its time, and the parts of a film must keep their order.
            for ((file, whole), mark) in ready.into_iter().zip(self.marks(0, many)?) {
                // Written to meanwhile: the hash is already wrong.
                let draft = t.get::<Draft>(&m::draft(OURS))?.unwrap_or_default();
                if files::keep(t, file.blob, &draft)?.changes != whole.changes {
                    return Err(ClientError::BadInput);
                }
                self.taken(t, OURS, draft, file.blob, of)?;
                // The key stays in the keyring: when the day is over, the file is over too.
                t.put(&m::blob(file.blob), &Blob { loose: false, ..whole })?;
                let seq = t.next(m::COUNTER)?;
                let file = File::new(t, seq, file.kind, file.blob, "")?.send(seq, 0, 0)?;
                let story = Story {
                    file,
                    id: mark.id,
                    time_ms: mark.time_ms,
                    to: now.clone(),
                    why: why.clone(),
                    seen: Vec::new(),
                    told: false,
                    lies: Vec::new(),
                    born: [0; 8],
                };
                t.put(&m::story(seq), &story)?;
            }
            Ok(())
        })?;
        // The name of the file on our service, and the end of the day.
        self.reread();
        self.aging.notify_one();
        self.emit(Event::Stories);
        Ok(())
    }

    /// Our stories that are still alive, the oldest first.
    pub fn my_stories(&self) -> Result<Vec<Mine>> {
        let (shelf, now, book) = (self.shelf()?, now_ms(), self.book()?);
        let people: Vec<Contact> =
            self.db.scan(&m::contacts())?.into_iter().map(|(_, c)| c).collect();
        let all = self.db.scan::<Story>(&m::stories())?.into_iter().map(|(_, s)| s);
        let alive = all.filter(|s| !over(s.time_ms, now));
        Ok(alive
            .map(|s| {
                let shown = |id| audience::shown(&people, &s.why, &shelf, id);
                let all = usize::from(attachments::count(s.file.size));
                let begun = s.lies.last() == book.mailbox.as_ref();
                let here = if begun { all - s.file.left.len().min(all) } else { 0 };
                let mut seen: Vec<_> =
                    s.seen.into_iter().filter_map(|(id, at)| Some((shown(id)?, at))).collect();
                // Our clock may have been ahead when they told us.
                seen.iter_mut().for_each(|(_, at)| *at = (*at).min(now));
                seen.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
                Mine {
                    seq: s.file.id,
                    kind: s.file.kind,
                    blob: s.file.blob,
                    time_ms: s.time_ms,
                    people: s.to.iter().filter(|id| shown(**id).is_some()).count(),
                    seen,
                    placed: book.mailbox.as_ref().map(|_| (here, all)),
                    told: s.told,
                }
            })
            .collect())
    }

    /// Takes a story back: from our mailbox, and from everybody who has heard of it.
    pub fn drop_story(&self, seq: u64) -> Result<()> {
        let mut after = After::default();
        self.db.write(|t| {
            let s: Story = t.get(&m::story(seq))?.ok_or(ClientError::NotFound)?;
            finish(self, t, s, true, &mut after)
        })?;
        after.done(self);
        Ok(())
    }
}

/// The letter that tells of this story.
fn tells(i: &Outgoing, story: &MessageId) -> bool {
    matches!(&i.payload, Payload::Content { id, raw } if id == story && raw.first() == Some(&STORY))
}

fn announce(client: &Client, t: &mut Tx<'_>, contact: u32, s: &Story) -> Result<()> {
    let mark = Mark { chat: contact, message: None, upload: None, id: s.id, time_ms: s.time_ms };
    client.enqueue_as(t, contact, vec![Wire::Story(m::media_content(&s.file))], &mark)?;
    Ok(())
}

/// The letter about the story goes to this contact no longer. `true`: they may have heard of it already.
fn unsay(
    client: &Client,
    t: &mut Tx<'_>,
    contact: u32,
    s: &Story,
    after: &mut After,
) -> Result<bool> {
    let ours = |i: &Outgoing| tells(i, &s.id);
    let waits = outbox::of(client, t, contact)?.into_iter().find(|(_, i)| ours(i));
    after.gone.extend(outbox::cancel(client, t, contact, ours)?);
    // One that has never been sealed was seen by nobody.
    Ok(s.told && waits.is_none_or(|(_, i)| i.sealed_ms != 0))
}

/// The story is over. `early`: its author has taken it back, and those who have heard of it are told so.
fn finish(client: &Client, t: &mut Tx<'_>, s: Story, early: bool, after: &mut After) -> Result<()> {
    for contact in s.to.iter().copied() {
        if Contact::load(t, contact)?.is_none() {
            continue;
        }
        if unsay(client, t, contact, &s, after)? && early {
            client.enqueue(t, contact, vec![Wire::Enough(s.id)])?;
        }
    }
    files::drop_blob(t, s.file.blob)?;
    t.del(&m::story(s.file.id))?;
    // Neither the key of the story nor those who have seen it are needed for this.
    for mailbox in s.lies {
        let name = To::own(&mailbox)?.chunk_id(&s.file.key)?;
        let left = Leaving { mailbox, name, until_ms: now_ms() + DAY_MS, next_ms: 0, tries: 0 };
        let seq = t.next(m::COUNTER)?;
        t.put(&m::leaving(seq), &left)?;
    }
    (after.reread, _) = (true, after.events.push(Event::Stories));
    Ok(())
}

/// Tells everybody who was chosen. Those who have been removed since are not told.
fn tell(client: &Client, seq: u64) -> Result<()> {
    client.db.write(|t| {
        let Some(mut s) = t.get::<Story>(&m::story(seq))?.filter(|s| !s.told) else {
            return Ok(());
        };
        for contact in s.to.iter().copied() {
            if Contact::load(t, contact)?.is_some_and(|c| !c.hidden) {
                announce(client, t, contact, &s)?;
            }
        }
        s.told = true;
        Ok::<_, ClientError>(t.put(&m::story(seq), &s)?)
    })?;
    client.emit(Event::Stories);
    client.wake.notify_waiters();
    Ok(())
}

pub(crate) async fn run(client: &Client) {
    loop {
        let woken = client.wake.notified();
        let next = match step(client).await {
            Ok(None) => continue,
            Ok(Some(next)) => next,
            Err(_) => PAUSE,
        };
        client.rest(woken, next).await;
    }
}

/// Puts our stories where everybody takes them from, and takes back those that are over. `None`: there may be more to do,
/// otherwise how long there will be nothing.
async fn step(client: &Client) -> Result<Option<Duration>> {
    let (now, book) = (now_ms(), client.book()?);
    let (mailbox, mut next) = (book.mailbox.as_ref(), PAUSE);
    let mut wait = |until: u64| next = next.min(Duration::from_millis(until.saturating_sub(now)));
    // Our clock was ahead when that was put off.
    let sane = |at: u64| if at > now + MAX_SEARCH_MS { 0 } else { at };
    // Here and not among the files: one of those may be with the people nearby for minutes.
    if let Some(end) = attachments::give_up(client)? {
        wait(end);
    }
    for (key, left) in client.db.scan::<Leaving>(&m::leaving_all())? {
        // Without a network there is nothing to do but to wait for it, and its coming wakes us.
        let next =
            if client.connected() { sane(left.next_ms) } else { u64::MAX }.min(left.until_ms);
        if next <= now {
            clean(client, &key, left).await?;
            return Ok(None);
        }
        wait(next);
    }
    let born = mailbox.and_then(|b| client.live().born.get(&b.at).copied());
    // One that does not answer is left alone by everybody.
    let rest = mailbox.map(To::own).transpose()?.map_or(Duration::ZERO, |to| client.rests(&to));
    let mut all: Vec<Story> =
        client.db.scan(&m::stories())?.into_iter().map(|(_, s): (_, Story)| s).collect();
    all.retain(|s| !over(s.time_ms, now));
    let there = |s: &Story| s.lies_in(mailbox) && Some(s.born) == born;
    // All of them first: a big one on its way to the mailbox, or a pause of it, says nothing about when people are told.
    for s in all.iter().filter(|s| !s.told) {
        // It may be full or away: then the story is taken from us, if anybody can come to us.
        let late = s.time_ms.saturating_add(ALONE_MS);
        let ours = book.direct && client.connected();
        if there(s) || mailbox.is_none() || ours && late <= now {
            tell(client, s.file.id)?;
            return Ok(None);
        }
        if ours {
            wait(late);
        }
    }
    for s in all.into_iter().filter(|s| !there(s)) {
        if let (Some(mailbox), Some(born)) = (mailbox, born)
            && client.connected()
        {
            let same = s.lies.last() == Some(mailbox) && s.born == born;
            let tried = if same { sane(s.file.next_ms) } else { 0 };
            let until = tried.max(now + rest.as_millis() as u64);
            if until <= now {
                place(client, s, mailbox, born).await?;
                return Ok(None);
            }
            wait(until);
        }
    }
    Ok(Some(next))
}

/// Puts the next chunks into our mailbox, all of them if it has started anew.
async fn place(client: &Client, s: Story, mailbox: &Mailbox, born: Born) -> Result<()> {
    let (seq, to) = (s.file.id, To::own(mailbox)?);
    if s.lies.last() != Some(mailbox) || s.born != born {
        return client.db.write(|t| {
            change(t, seq, |s| {
                s.lies.retain(|b| b != mailbox);
                s.lies.push(mailbox.clone());
                s.born = born;
                s.file.left = (0..attachments::count(s.file.size)).collect();
                (s.file.tries, s.file.next_ms) = (0, 0);
            })
        });
    }
    let (ticket, id, count) =
        (*to.ticket, to.chunk_id(&s.file.key)?, attachments::count(s.file.size));
    // It had no room the last time: one is enough to learn whether it has now.
    let most = if s.file.tries > 0 { 1 } else { PARALLEL };
    let puts = s.file.left.iter().take(most).copied().map(async |index| {
        let chunk = attachments::chunk(client, &s.file, index).ok()?;
        let request = Request::StoryPut { ticket, id, index, count, born, chunk };
        match client.request(&to, &request, || ()).await {
            Ok(Response::Empty) => Some(index),
            Ok(Response::Born(now)) => {
                client.born(to.at, now);
                None
            }
            _ => None,
        }
    });
    let done: Vec<u16> = join_all(puts).await.into_iter().flatten().collect();
    client.db.write(|t| {
        change(t, seq, |s| {
            // It has started anew while we were asking: what it took is gone.
            if s.born != born || s.lies.last() != Some(mailbox) {
                return;
            }
            s.file.left.retain(|i| !done.contains(i));
            s.file.tries = if done.is_empty() { s.file.tries + 1 } else { 0 };
            s.file.next_ms =
                if done.is_empty() { now_ms() + search_pause(s.file.tries) } else { 0 };
        })
    })?;
    client.emit(Event::Stories);
    Ok(())
}

/// There is room in the mailbox again: a pause that has grown to hours is over.
fn room(t: &mut Tx<'_>) -> Result<()> {
    for (key, mut s) in t.scan::<Story>(&m::stories())? {
        if s.file.next_ms != 0 {
            s.file.next_ms = 0;
            t.put(&key, &s)?;
        }
    }
    Ok(())
}

/// The mailbox answers again, or is another one.
pub(crate) fn again(t: &mut Tx<'_>) -> Result<()> {
    room(t)?;
    for (key, left) in t.scan::<Leaving>(&m::leaving_all())? {
        if left.next_ms != 0 {
            t.put(&key, &Leaving { next_ms: 0, ..left })?;
        }
    }
    Ok(())
}

/// Takes a story that is over out of a mailbox. One that does not answer for a day has forgotten it by itself.
async fn clean(client: &Client, key: &[u8], mut left: Leaving) -> Result<()> {
    let now = now_ms();
    let done = left.until_ms <= now || {
        let to = To::own(&left.mailbox)?;
        let request = Request::StoryDrop { ticket: *to.ticket, id: left.name };
        client.rests(&to).is_zero()
            && matches!(client.request(&to, &request, || ()).await, Ok(Response::Empty))
    };
    client.db.write(|t| {
        if done {
            t.del(key)?;
            // What another mailbox has refused to delete is not asked for sooner because of it.
            return room(t);
        }
        left.tries += 1;
        left.next_ms = now + search_pause(left.tries);
        Ok(t.put(key, &left)?)
    })
}

/// A chunk for somebody who has come to us for it. While the story lies in our mailbox nobody has to: a phone cannot serve
/// everybody, and whoever asks here all the same would only drain it.
pub(crate) fn serve(client: &Client, seq: u64, index: u16) -> Option<Vec<u8>> {
    let s: Story = client.db.get(&m::story(seq)).ok()??;
    let book = client.book().ok()?;
    let silent = |at: &Onion| client.live().mail.contains_key(at);
    let there = s.lies_in(book.mailbox.as_ref())
        && s.lies.last().is_some_and(|b| {
            !silent(&b.at) && client.live().born.get(&b.at).is_none_or(|born| *born == s.born)
        });
    if there || over(s.time_ms, now_ms()) {
        return None;
    }
    attachments::chunk(client, &s.file, index).ok()
}

/// A contact says that they have seen our story `id`.
pub(crate) fn watched(
    t: &mut Tx<'_>,
    contact: u32,
    id: &MessageId,
    time_ms: u64,
    after: &mut After,
) -> Result<()> {
    let now = now_ms();
    let all = t.scan::<Story>(&m::stories())?.into_iter();
    for (key, mut s) in all.filter(|(_, s)| s.id == *id) {
        if s.to.contains(&contact) && s.seen.iter().all(|(who, _)| *who != contact) {
            // Their clock may be wrong, but nobody sees a story before it is published or later than now.
            let at = if (s.time_ms..=now).contains(&time_ms) { time_ms } else { now };
            s.seen.push((contact, at));
            t.put(&key, &s)?;
            after.events.push(Event::Stories);
        }
    }
    Ok(())
}

// --- theirs ---

/// A contact has published a story. One that is too old or not as it should be is accepted and forgotten: refused, it would
/// come again for a day.
pub(crate) fn came(
    t: &mut Tx<'_>,
    c: &Contact,
    content: (&MessageId, u64),
    media: Media,
    mark: Vec<u8>,
    after: &mut After,
) -> Result<()> {
    let ((id, made_ms), now) = (content, now_ms());
    let time_ms = made_ms.min(now);
    let fits = (1..=MAX_STORY).contains(&(media.size as usize)) && media.duration_ms <= MAX_MS;
    let name = t.name(id)?;
    let key = m::tale(c.id, &name);
    // Somebody whom only a group needs may have written to us: the letter comes after this one, and then the story is shown.
    if !fits || over(time_ms, now) || t.has(&key)? {
        return Ok(());
    }
    let all = t.scan::<Tale>(&m::tales(c.id))?;
    // Twice as many as anybody can publish: that some have been taken back may be told later than of those in their place.
    if all.iter().filter(|(_, s)| !over(s.time_ms, now)).count() >= 2 * MAX_ALIVE {
        return Ok(());
    }
    // Nobody sees what comes under a number that only a group needs, and in a hidden chat only who knows its password.
    let shade = |t: &Tx<'_>, c: &Contact| -> Result<u8> {
        let corner = t.get::<Corner>(&m::corner(c.id))?;
        let hidden = corner.is_some_and(|corner| corner.hidden.is_some());
        Ok(if c.hidden { 2 } else { hidden.into() })
    };
    // Told of once more under another number of theirs, it stays where it is, and only out of the shade it moves here: with
    // what has been seen and loaded of it. What is still being loaded comes from the old number, and may never end.
    let (mut blob, mut seen) = (None, false);
    for other in groups::numbers(t, c.id)? {
        let there = m::tale(other.id, &name);
        let Some(mut old) = t.get::<Tale>(&there)? else { continue };
        if shade(t, c)? >= shade(t, &other)? {
            return Ok(());
        }
        seen |= old.seen;
        if let Some(file) = old.blob.filter(|_| blob.is_none())
            && !t.has(&m::download(file))?
        {
            blob = old.blob.take();
        }
        erase(t, &there, &old)?;
    }
    let (kind, Media { key: secret, size, hash, .. }) = (m::media_kind(&media), media);
    let (contact, id) = (c.id, *id);
    let tale =
        Tale { contact, id, time_ms, made_ms, kind, key: secret, size, hash, mark, blob, seen };
    t.put(&key, &tale)?;
    after.events.push(Event::Stories);
    Ok(())
}

fn erase(t: &mut Tx<'_>, key: &[u8], s: &Tale) -> Result<()> {
    if let Some(blob) = s.blob {
        attachments::forget(t, blob)?;
    }
    Ok(t.del(key)?)
}

/// Its author has taken it back. `false`: it was no story.
pub(crate) fn withdrawn(t: &mut Tx<'_>, contact: u32, id: &MessageId) -> Result<bool> {
    let key = m::tale(contact, &t.name(id)?);
    let Some(s) = t.get::<Tale>(&key)? else { return Ok(false) };
    erase(t, &key, &s)?;
    Ok(true)
}

/// All stories of this contact.
pub(crate) fn hush(t: &mut Tx<'_>, contact: u32) -> Result<()> {
    for (key, s) in t.scan::<Tale>(&m::tales(contact))? {
        erase(t, &key, &s)?;
    }
    Ok(())
}

/// Somebody was blocked: nothing is shown from them, and what they have not heard of yet they will not hear of.
pub(crate) fn part(client: &Client, t: &mut Tx<'_>, contact: u32, after: &mut After) -> Result<()> {
    hush(t, contact)?;
    for (key, mut s) in t.scan::<Story>(&m::stories())? {
        if s.to.contains(&contact) && !unsay(client, t, contact, &s, after)? {
            s.to.retain(|id| *id != contact);
            t.put(&key, &s)?;
        }
    }
    Ok(())
}

/// The contact is gone: with their stories, and with the traces of them in ours. Under another number the same person stays.
/// Called while the letters to them still wait.
pub(crate) fn forget(client: &Client, t: &mut Tx<'_>, gone: &Contact) -> Result<()> {
    hush(t, gone.id)?;
    let all = t.scan::<Contact>(&m::contacts())?;
    let other = audience::same(&all, std::slice::from_ref(gone), gone);
    for (key, mut s) in t.scan::<Story>(&m::stories())? {
        let why = s.why.contains(&gone.id);
        if why {
            s.why.retain(|id| *id != gone.id);
            s.why.extend(other);
        }
        if s.to.contains(&gone.id) {
            let seen = s.seen.iter().find(|(id, _)| *id == gone.id).map(|(_, at)| *at);
            s.to.retain(|id| *id != gone.id);
            s.seen.retain(|(id, _)| *id != gone.id);
            if let Some(id) = other {
                if !s.to.contains(&id) {
                    s.to.push(id);
                    let ours = |i: &Outgoing| tells(i, &s.id);
                    let waits = outbox::of(client, t, gone.id)?.into_iter().find(|(_, i)| ours(i));
                    if let Some((_, old)) = waits.filter(|_| s.told) {
                        announce(client, t, id, &s)?;
                        outbox::heard(client, t, id, old.sealed_ms, ours)?;
                    }
                }
                let known = s.seen.iter().any(|(who, _)| *who == id);
                s.seen.extend(seen.filter(|_| !known).map(|at| (id, at)));
            }
        } else if !why {
            continue;
        }
        t.put(&key, &s)?;
    }
    Ok(())
}

/// A backup takes no stories: they are to be over in a day.
pub(crate) fn strip(t: &mut Tx<'_>) -> Result<()> {
    for (key, s) in t.scan::<Tale>(&m::tales_all())? {
        erase(t, &key, &s)?;
    }
    for (key, s) in t.scan::<Story>(&m::stories())? {
        files::drop_blob(t, s.file.blob)?;
        t.del(&key)?;
    }
    for key in t.keys(&m::leaving_all())? {
        t.del(&key)?;
    }
    Ok(())
}

/// Ends the stories whose day is over. Returns when the next one will be.
pub(crate) fn sweep(client: &Client) -> Result<Option<u64>> {
    let now = now_ms();
    let mine = client.db.scan::<Story>(&m::stories())?;
    let theirs = client.db.scan::<Tale>(&m::tales_all())?;
    let times = || mine.iter().map(|(_, s)| s.time_ms).chain(theirs.iter().map(|(_, s)| s.time_ms));
    // The second: the clock was ahead and has been put right.
    let due = |time: u64| over(time, now) || time > now;
    if times().any(due) {
        let mut after = After::default();
        let done = client.db.write(|t| {
            // The parts of a film stay in their order, also if only the last ones were ahead.
            let mut next = now.saturating_add(1);
            for (key, _) in mine.iter().rev() {
                match t.get::<Story>(key)? {
                    Some(s) if over(s.time_ms, now) => finish(client, t, s, false, &mut after)?,
                    Some(s) if s.time_ms >= next => {
                        next = next.saturating_sub(1);
                        t.put(key, &Story { time_ms: next, ..s })?;
                    }
                    _ => {}
                }
            }
            for (key, _) in theirs.iter().filter(|(_, s)| due(s.time_ms)) {
                match t.get::<Tale>(key)? {
                    Some(s) if over(s.time_ms, now) => erase(t, key, &s)?,
                    Some(s) => t.put(key, &Tale { time_ms: now, ..s })?,
                    None => {}
                }
            }
            Ok::<_, ClientError>(())
        });
        if let Err(e) = done {
            // With a full disk too: what is over leaves the screen even if it cannot be deleted yet. Nothing else has happened,
            // and the next try is in a minute.
            client.emit(Event::Stories);
            return Err(e);
        }
        after.events.push(Event::Stories);
        after.done(client);
    }
    Ok(times().filter(|time| !due(*time)).min().map(|time| time + DAY_MS))
}

impl Client {
    fn tale(&self, contact: u32, id: &MessageId) -> Result<(Vec<u8>, Tale)> {
        self.shown(contact)?;
        let key = m::tale(contact, &self.db.name(id)?);
        let tale: Tale = self.db.get(&key)?.ok_or(ClientError::NotFound)?;
        if over(tale.time_ms, now_ms()) { Err(ClientError::NotFound) } else { Ok((key, tale)) }
    }

    /// The stories of our contacts that are still alive, the oldest first.
    pub fn stories(&self) -> Result<Vec<Theirs>> {
        let (shelf, now) = (self.shelf()?, now_ms());
        let all = self.db.scan::<Contact>(&m::contacts())?.into_iter();
        // Only a group needs these, there is no chat with them yet.
        let apart: HashSet<u32> = all.filter(|(_, c)| c.hidden).map(|(_, c)| c.id).collect();
        let mut out = Vec::new();
        for (_, s) in self.db.scan::<Tale>(&m::tales_all())? {
            if shelf.veiled(s.contact) || apart.contains(&s.contact) || over(s.time_ms, now) {
                continue;
            }
            let state = match s.blob {
                None => Loaded::No,
                Some(blob) => match self.db.get::<Download>(&m::download(blob))? {
                    Some(d) if d.held => Loaded::Failed,
                    Some(d) => {
                        let comes = self.live().arriving.get(&blob).copied().unwrap_or_default();
                        let here = d.have.iter().filter(|have| **have).count() + comes;
                        Loaded::Comes { here: here.min(d.have.len()), all: d.have.len() }
                    }
                    None if !self.db.has(&m::blob(blob))? => Loaded::Failed,
                    None => Loaded::Ready(blob),
                },
            };
            let Tale { contact, id, kind, size, time_ms, seen, made_ms, .. } = s;
            out.push((made_ms, Theirs { contact, id, kind, size, time_ms, seen, state }));
        }
        out.sort_by_key(|(made, _)| *made);
        Ok(out.into_iter().map(|(_, s)| s).collect())
    }

    /// The person wants to see this story: only now is it loaded. Once more, if it could not be found before.
    pub fn open_story(&self, contact: u32, id: &MessageId) -> Result<()> {
        let (key, _) = self.tale(contact, id)?;
        self.db.write(|t| {
            let mut s: Tale = t.get(&key)?.ok_or(ClientError::NotFound)?;
            // Without its file it was not what the author had said, or the disk has lost its key.
            if let Some(blob) = s.blob.filter(|b| t.has(&m::blob(*b)).unwrap_or(true)) {
                if let Some(mut d) = t.get::<Download>(&m::download(blob))?.filter(|d| d.held) {
                    (d.held, d.next_ms, d.tries, d.created_ms) = (false, 0, 0, now_ms());
                    t.put(&m::download(blob), &d)?;
                }
                return Ok(());
            }
            let file = (s.key.clone(), s.size, s.hash);
            let download = Download::new((contact, contact), s.id, s.mark.clone(), file);
            let seq = attachments::begin(t, Download { story: true, ..download }, false)?;
            s.blob = Some(seq);
            Ok::<_, ClientError>(t.put(&key, &s)?)
        })?;
        // The person is waiting. But to call the author now is to look for letters in their mailbox in the same seconds:
        // it would see which of its writers has come for the story.
        let book = self.book()?;
        let mailbox = book.routes.get(&contact).map(|r| r.place.mailbox.as_ref().map(|b| b.at));
        if let Some(Some(at)) = mailbox {
            self.live().mail_apart.remove(&at);
        }
        self.hurry((mailbox == Some(None)).then_some(contact));
        self.wake.notify_waiters();
        self.emit(Event::Stories);
        Ok(())
    }

    /// The story is on the screen: its author will learn who has seen it and when.
    pub fn watch_story(&self, contact: u32, id: &MessageId) -> Result<()> {
        let (key, _) = self.tale(contact, id)?;
        self.db.write(|t| {
            let mut s: Tale = t.get(&key)?.ok_or(ClientError::NotFound)?;
            let Some(blob) = s.blob.filter(|_| !s.seen) else { return Ok(()) };
            if t.has(&m::download(blob))? || !t.has(&m::blob(blob))? {
                return Ok(());
            }
            s.seen = true;
            t.put(&key, &s)?;
            let next_ms = now_ms().saturating_add(linger(self.options.pause)?);
            // Its author may have deleted this number of ours and told of it under another one: they count only that.
            for c in groups::numbers(t, contact)? {
                if c.id == contact || matches!(c.stage, Stage::Active) {
                    let Mark { id, time_ms, .. } = self.mark(c.id)?;
                    let raw = Content { id, time_ms, body: Wire::Watched(s.id) }.encode()?;
                    let item = Outgoing::new(c.id, Payload::Content { id, raw }, time_ms);
                    self.add_item(t, &Outgoing { next_ms, ..item })?;
                }
            }
            Ok::<_, ClientError>(())
        })?;
        self.wake.notify_waiters();
        self.emit(Event::Stories);
        Ok(())
    }

    /// Answers a story in the chat with its author. A reaction is one smile.
    pub fn answer_story(
        &self,
        contact: u32,
        id: &MessageId,
        text: impl Into<Styled>,
        reaction: bool,
    ) -> Result<()> {
        let ((key, _), text) = (self.tale(contact, id)?, text.into().trim());
        // A reaction has no emphasis: it is compared as a whole.
        if reaction && !is_emoji(text.raw()) {
            return Err(ClientError::BadInput);
        }
        let text = text.hide_marked();
        self.post_as(contact, None, Some(About { id: *id, reaction }), |t, _| {
            // Its author may have taken it back this very moment.
            if t.has(&key)? { Ok(Body::Text(text)) } else { Err(ClientError::NotFound) }
        })
    }

    /// What a letter about a story shows of it: our own copy, while there is one. Nothing of it ever comes with the letter.
    pub(crate) fn scene(&self, chat: u32, outgoing: bool, id: &MessageId) -> Result<Option<Scene>> {
        let now = now_ms();
        if outgoing {
            let tale: Option<Tale> = self.db.get(&m::tale(chat, &self.db.name(id)?))?;
            let Some(s) = tale.filter(|s| !over(s.time_ms, now)) else { return Ok(None) };
            let Some(blob) = s.blob else { return Ok(None) };
            let ready = self.db.has(&m::blob(blob))? && !self.db.has(&m::download(blob))?;
            return Ok(ready.then_some(Scene { kind: s.kind, blob }));
        }
        let mut all = self.db.scan::<Story>(&m::stories())?.into_iter().map(|(_, s)| s);
        let ours = all.find(|s| s.id == *id && !over(s.time_ms, now));
        Ok(ours.map(|s| Scene { kind: s.file.kind, blob: s.file.blob }))
    }

    /// Our mailbox has named its start. If it is another one, everything we had left there is gone.
    pub(crate) fn born(&self, at: Onion, born: Born) {
        let before = self.live().born.insert(at, born);
        let lost = before.is_some_and(|before| before != born);
        if before != Some(born) {
            // Remembered, for it may start anew while we are away. Whatever a story waited for there is of the past.
            let kept = self.db.write(|t| {
                let s: Settings = t.get(m::SETTINGS)?.ok_or(DbError::Damaged)?;
                let former = s.former.iter().map(|old| old.mailbox.at);
                let ours: HashSet<Onion> = s.mailbox.iter().map(|b| b.at).chain(former).collect();
                let mut all: Vec<(Onion, Born)> = t.get(m::BORN)?.unwrap_or_default();
                all.retain(|(old, _)| *old != at);
                all.push((at, born));
                all.retain(|(at, _)| ours.contains(at));
                t.put(m::BORN, &all)?;
                if lost {
                    outbox::lost_for_good(t)?;
                }
                again(t)
            });
            if kept.is_err() {
                // Then it has to say it again: what was in it is not in the queue yet.
                let mut live = self.live();
                match before {
                    Some(before) => live.born.insert(at, before),
                    None => live.born.remove(&at),
                };
            }
        }
        if lost {
            outbox::lost_there(self);
        }
        self.wake.notify_waiters();
    }
}

#[cfg(test)]
mod tests;
