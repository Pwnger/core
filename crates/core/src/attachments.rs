//! §10: attachments. A file is cut into 16 KiB chunks, each under its own key. The recipient takes them from the sender
//! by itself; chunks go to a mailbox only if the letter about the file landed there too.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use msgr_net::crypto::{Digest, Key, ZERO_NONCE, expand, open, random, seal};
use msgr_net::link::Failure;
use msgr_net::store::{CHUNK, Request, Response};
use tokio::time::timeout;
use zeroize::Zeroizing;

use crate::client::{Client, ClientError, Event, Result, Unwanted, now_ms};
use crate::content::{Media, MessageId};
use crate::db::{DbError, Tx};
use crate::files::{self, Blob, PIECE, SMALL};
use crate::media::is_face;
use crate::model::{
    self as m, Attached, Body, Contact, Download, Draft, Group, Kind, MessageStatus, Settings,
    Upload,
};
use crate::network::To;
pub use crate::places::{chunk_id, mailbox_chunk_id};
use crate::{cards, outbox, stories};

pub(crate) const PLAIN: usize = CHUNK - 16;
/// Chunks in a piece of a file in the database.
const EACH: u16 = (PIECE / PLAIN) as u16;
/// Bigger files do not come until the person asks for them.
const AUTO: u32 = 16 << 20;
/// All together do not come unasked either, until the person opens the chat again: somebody could fill the disk.
const UNASKED: u64 = if cfg!(test) { 1 << 20 } else { 256 << 20 };
/// Chunks in flight at once: a round trip over Tor takes about a second, and the circuit holds more than one chunk.
pub(crate) const PARALLEL: usize = 12;
const GIVE_UP_MS: u64 = 14 * 86_400_000;
/// So long nothing comes of a story before the person, who is waiting for it, is told that it is not there.
const STORY_MS: u64 = 120_000;
/// How long before a damaged file from a channel is downloaded again.
const AGAIN_MS: u64 = 6 * 3_600_000;
/// Stored in place of the receive time: the file was never assembled and must not be acknowledged.
pub(crate) const LOST: u64 = 1 << 63;

/// Such a mark made now: it is forgotten in its time like the others.
pub(crate) fn never() -> u64 {
    LOST | now_ms()
}

pub(crate) fn count(size: u32) -> u16 {
    // Sizes are limited by MAX_FILE, so there are at most 16 384 chunks.
    (size as usize).div_ceil(PLAIN) as u16
}

fn chunk_key(key: &Key, i: u16) -> Result<Key> {
    Ok(expand(&key[..], &[b"msgr/v1/chunk/key", &i.to_be_bytes()])?)
}

fn aad(i: u16, n: u16) -> Vec<u8> {
    [i.to_be_bytes(), n.to_be_bytes()].concat()
}

/// `part` is what the file holds in the place of chunk `i`, `size` is the size of the whole file.
pub fn seal_chunk(key: &Key, mut part: Vec<u8>, i: u16, size: u32) -> Result<Vec<u8>> {
    if part.is_empty() || part.len() > PLAIN {
        return Err(ClientError::Internal);
    }
    part.resize(PLAIN, 0);
    Ok(seal(&*chunk_key(key, i)?, ZERO_NONCE, &aad(i, count(size)), part)?)
}

/// Chunk `i` of our file, ready for the road.
pub(crate) fn chunk(client: &Client, u: &Upload, i: u16) -> Result<Vec<u8>> {
    let part = client.read_part(u.blob, u32::from(i) * PLAIN as u32, PLAIN as u32, |_| true)?;
    seal_chunk(&u.key, part, i, u.size)
}

pub(crate) fn open_chunk(d: &Download, i: u16, data: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let key = chunk_key(&d.key, i).ok()?;
    open(&key, ZERO_NONCE, &aad(i, count(d.size)), data).ok().map(Zeroizing::new)
}

/// Our group has come back from a copy, and whoever was removed since then is in it again: nobody gets its files before we
/// have looked through the list.
fn unsure(client: &Client, u: &Upload) -> bool {
    let group = || client.db.get::<Group>(&m::group(u.chat));
    // A group that cannot be read may be such a one. In a channel there is none.
    u.chat != u.contact && !group().is_ok_and(|g| g.is_none_or(|g| !g.unsure))
}

/// A chunk for a recipient who came for it directly.
pub(crate) fn serve(client: &Client, upload: u64, i: u16) -> Option<Vec<u8>> {
    let u: Upload = client.db.get(&m::upload(upload)).ok()??;
    // A group that was given up meanwhile is not unsure any more, but its files have gone with it.
    if unsure(client, &u) || !client.db.has(&m::upload(upload)).ok()? {
        return None;
    }
    let chunk = chunk(client, &u, i).ok()?;
    // Chunks are asked for in order: the one he wants now says what he already has.
    given(client, &u, i);
    Some(chunk)
}

/// The receiver has `done` chunks of this file. Shown once per percent: there may be thousands.
fn given(client: &Client, u: &Upload, done: u16) {
    let percent = |n: u16| u32::from(n) * 100 / u32::from(count(u.size).max(1));
    let shown = {
        let mut live = client.live();
        let now = live.given.entry(u.id).or_default();
        let before = std::mem::replace(now, done.max(*now));
        percent(*now) > percent(before)
    };
    if shown {
        client.emit(Event::Messages(u.chat));
    }
}

/// A file that is going to be sent to recipients.
pub(crate) struct File {
    message: u64,
    file: Attached,
    size: u32,
    hash: Digest,
}

impl File {
    /// The file of letter `message`, whole and with a known hash.
    pub fn new(t: &Tx<'_>, message: u64, kind: Kind, blob: u64, name: &str) -> Result<Self> {
        let Blob { size, hash, once, .. } = t.get(&m::blob(blob))?.ok_or(ClientError::NotFound)?;
        let file = Attached { kind, blob, name: name.to_owned(), once: once.is_some() };
        Ok(Self { message, file, size, hash: hash.ok_or(ClientError::NotFound)? })
    }

    /// The transfer of this file to one recipient.
    pub fn send(&self, id: u64, contact: u32, chat: u32) -> Result<Upload> {
        let Self { message, file: Attached { kind, blob, name, once }, size, hash } = self;
        let (message, kind, blob, size, hash) = (*message, *kind, *blob, *size, *hash);
        let once = *once;
        let (key, left, name) = (Zeroizing::new(random()?), Vec::new(), name.clone());
        Ok(Upload {
            id,
            contact,
            chat,
            message,
            blob,
            key,
            kind,
            once,
            name,
            hash,
            size,
            left,
            round: 0,
            home: false,
            turn: 0,
            owes: false,
            next_ms: 0,
            tries: 0,
        })
    }
}

impl Client {
    /// Sends a ready file. Photos and voice go through `media` first.
    pub fn send_media(&self, chat: u32, file: Vec<u8>, kind: Kind) -> Result<()> {
        self.answer_media(chat, None, file, kind, false)
    }

    /// The same in answer to the letter `to`. `once` means for one viewing.
    pub fn answer_media(
        &self,
        chat: u32,
        to: Option<u64>,
        file: Vec<u8>,
        kind: Kind,
        once: bool,
    ) -> Result<()> {
        let blob = self.new_file()?;
        let name = if kind == Kind::File { "file".into() } else { String::new() };
        let sent = self
            .write_file(blob, 0, &file)
            .and_then(|()| self.send_file(chat, to, Attached { kind, blob, name, once }));
        if sent.is_err() {
            self.drop_file(blob)?;
        }
        sent
    }

    /// Sends a file that already lies in the database. A draft that held it lets it go.
    pub fn send_file(&self, chat: u32, to: Option<u64>, file: Attached) -> Result<()> {
        self.send_made(chat, to, file, None)
    }

    /// The same for a file made of the recording `of`: the draft that held the recording drops it.
    pub fn send_made(
        &self,
        chat: u32,
        to: Option<u64>,
        file: Attached,
        of: Option<u64>,
    ) -> Result<()> {
        let Attached { kind, blob, name, once } = file;
        // A file is only saved, and a place is a file only to be destroyed.
        let kept = matches!(kind, Kind::File | Kind::Sticker { .. } | Kind::Set { .. });
        if once && kept || !once && kind == Kind::Spot {
            return Err(ClientError::BadInput);
        }
        if !self.sound(blob, kind, &name)? {
            return Err(ClientError::BadInput);
        }
        let name = match kind {
            Kind::File => files::file_name(&name),
            Kind::Set { .. } => name,
            _ => String::new(),
        };
        let whole = self.hashed(blob, kind)?;
        // The message goes out at once: the recipient will see that a file is on its way.
        self.post(chat, to, |t, seq| {
            // In the same transaction: the person may be giving up direct delivery at this very moment.
            passes(t, chat, whole.size)?;
            let draft = t.get::<Draft>(&m::draft(chat))?.unwrap_or_default();
            let size = whole.size;
            // Written to meanwhile: the hash is already wrong.
            if files::keep(t, blob, &draft)?.changes != whole.changes {
                return Err(ClientError::BadInput);
            }
            let mut header = Blob { loose: false, ..whole };
            if once {
                header.once = Some(seq);
            } else {
                // Nothing to vanish: the key may lie with the file.
                header.key = Some(files::key(t, blob)?);
                t.gone.push(blob);
            }
            t.put(&m::blob(blob), &header)?;
            self.taken(t, chat, draft, blob, of)?;
            Ok(Body::Media { kind, blob, size, name, ready: true, once })
        })?;
        self.reread();
        Ok(())
    }

    /// The file `blob` has left the draft, or it was made of the recording `of` that waits there.
    pub(crate) fn taken(
        &self,
        t: &mut Tx<'_>,
        chat: u32,
        draft: Draft,
        blob: u64,
        of: Option<u64>,
    ) -> Result<()> {
        let Some(old) = draft.blob().filter(|old| *old == blob || Some(*old) == of) else {
            return Ok(());
        };
        if old != blob {
            files::drop_blob(t, old)?;
        }
        self.put_draft(t, chat, Draft { file: None, ..draft })
    }

    /// The whole file if it is already on the device. For pictures and voice: big files are read in
    /// parts by `read_file`.
    pub fn media(&self, blob: u64) -> Result<Option<Vec<u8>>> {
        let here = self.db.get::<Blob>(&m::blob(blob))?.filter(|b| b.hash.is_some());
        here.map(|b| self.read_file(blob, 0, b.size)).transpose()
    }

    /// The person wants this file now, or not yet. What has already come stays.
    pub fn hold_file(&self, chat: u32, seq: u64, held: bool) -> Result<()> {
        self.shown(chat)?;
        self.db.write(|t| {
            let msg = t.get::<m::Message>(&m::message(chat, seq))?.ok_or(ClientError::NotFound)?;
            let Body::Media { blob, .. } = msg.body else { return Err(ClientError::NotFound) };
            if let Some(mut d) = t.get::<Download>(&m::download(blob))? {
                (d.held, d.next_ms, d.tries) = (held, 0, 0);
                if !held {
                    // The time to give up counts from the request: until then nobody was looking for it.
                    d.created_ms = now_ms();
                }
                t.put(&m::download(blob), &d)?;
            }
            if !held {
                welcome(t)?;
            }
            Ok(())
        })?;
        if !held {
            // Neighbours may have brought pieces of it already.
            self.live().recheck = true;
            self.recheck_carried()?;
            // One that is just being taken from a neighbour as somebody else's is found the next time.
            self.live().recheck = true;
        }
        self.wake.notify_waiters();
        self.emit(Event::Messages(chat));
        Ok(())
    }
}

/// Pieces brought by neighbours and pushed out since are welcome again.
fn welcome(t: &mut Tx<'_>) -> Result<()> {
    for (key, k) in t.scan::<m::Known>(&m::known_all())? {
        if k.kind == 3 && k.seq.is_none() && !k.own {
            t.del(&key)?;
        }
    }
    Ok(())
}

pub(crate) fn start_download(
    t: &mut Tx<'_>,
    contact: u32,
    chat: u32,
    id: MessageId,
    seen: Vec<u8>,
    media: Media,
) -> Result<Body> {
    let kind = m::media_kind(&media);
    if media.size == 0 || media.size as usize > files::most(kind) {
        return Err(ClientError::TooLarge);
    }
    let unasked = t.get::<u64>(&m::unasked(chat))?.unwrap_or(0) + u64::from(media.size);
    let held = media.size > AUTO || unasked > UNASKED;
    if !held {
        t.put(&m::unasked(chat), &unasked)?;
    }
    let Media { size, name, once, .. } = media;
    let file = Download::new((contact, chat), id, seen, (media.key, size, media.hash));
    let blob = begin(t, Download { held, ..file }, once)?;
    Ok(Body::Media { kind, blob, size, name, ready: false, once })
}

impl Download {
    pub(crate) fn new(
        (contact, chat): (u32, u32),
        id: MessageId,
        seen: Vec<u8>,
        (key, size, hash): (Key, u32, Digest),
    ) -> Self {
        Self {
            contact,
            chat,
            id,
            seen,
            message: 0,
            blob: 0,
            have: vec![false; count(size).into()],
            story: false,
            held: false,
            key,
            size,
            hash,
            next_ms: 0,
            tries: 0,
            created_ms: now_ms(),
        }
    }

    /// What is drawn anew when more of it has come.
    fn news(&self) -> Event {
        if self.story { Event::Stories } else { Event::Messages(self.chat) }
    }
}

/// The pieces come later, but the file already has its place. Its number is that of the letter too.
pub(crate) fn begin(t: &mut Tx<'_>, d: Download, once: bool) -> Result<u64> {
    // They may have come before this letter. Only from whom we meet nearby: the list is long.
    let near = |c: Contact| c.near_day + outbox::NEAR_DAYS >= crate::client::today();
    let carried = !d.held && !d.story && d.size as usize <= SMALL;
    if carried && Contact::load(t, d.contact)?.is_some_and(near) {
        welcome(t)?;
    }
    let seq = t.next(m::COUNTER)?;
    let header = Blob { size: d.size, once: once.then_some(seq), ..Blob::default() };
    files::create(t, seq, header, once || d.story)?;
    t.put(&m::download(seq), &Download { message: seq, blob: seq, ..d })?;
    Ok(seq)
}

/// The not yet assembled file from this letter.
pub(crate) fn awaited(t: &Tx<'_>, seen: &[u8]) -> Result<Option<Download>> {
    let all = t.scan::<Download>(&m::downloads())?;
    Ok(all.into_iter().map(|(_, d)| d).find(|d| d.seen == seen))
}

/// The sender changed the contact and sent the letter about the same file again: from here on take it there. Letters to a
/// group go to the contact whose session was made last, and a copy from an older one could be late: go back to that only if
/// the file was not found here.
pub(crate) fn redirect(
    t: &mut Tx<'_>,
    mut d: Download,
    c: &Contact,
    media: &Media,
) -> Result<bool> {
    let other = if d.contact == c.id {
        // What was to be sent has been given a new key meanwhile, and the old one opens nothing.
        d.key != media.key
    } else {
        let old = Contact::load(t, d.contact)?.map(|old| (old.made, old.id));
        d.tries > 0 || old < Some((c.made, c.id))
    };
    let moved = other && d.hash == media.hash && d.size == media.size;
    if moved {
        (d.contact, d.key) = (c.id, media.key.clone());
        (d.next_ms, d.tries) = (0, 0);
        t.put(&m::download(d.blob), &d)?;
    }
    Ok(moved)
}

/// Deletes the file of a letter together with everything that is still moving it.
pub(crate) fn forget(t: &mut Tx<'_>, blob: u64) -> std::result::Result<(), DbError> {
    for (key, u) in t.scan::<Upload>(&m::uploads())? {
        if u.blob == blob {
            t.del(&key)?;
        }
    }
    if let Some(d) = t.get::<Download>(&m::download(blob))? {
        loose_chunks(t, &d)?;
        t.del(&m::download(blob))?;
        // Whoever sends it once more must not hear that we have it.
        t.put(&d.seen, &never())?;
    }
    files::drop_blob(t, blob)
}

/// Whether a file of this size can go to this chat at all.
pub(crate) fn passes(t: &Tx<'_>, chat: u32, size: u32) -> Result<()> {
    let direct = t.get::<Settings>(m::SETTINGS)?.ok_or(DbError::Damaged)?.direct;
    if size as usize > SMALL && !direct && !t.has(&m::channel(chat))? {
        return Err(ClientError::NeedsDirect);
    }
    Ok(())
}

/// Whether somebody is still to get a file that no mailbox has room for, even one we have not met yet.
pub(crate) fn big_ones_go(t: &Tx<'_>) -> Result<bool> {
    for (_, u) in t.scan::<Upload>(&m::uploads())? {
        if u.size as usize > SMALL && !t.has(&m::channel(u.chat))? {
            return Ok(true);
        }
    }
    for (key, l) in t.scan::<m::Later>(&m::later_all())? {
        let msg = t.get::<m::Message>(&m::message(l.group, m::seq_of(&key)))?;
        if matches!(msg.map(|msg| msg.body), Some(Body::Media { size, .. }) if size as usize > SMALL)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The one-time file of a letter that everyone has got or never will: our copy goes too.
pub(crate) fn settle(t: &mut Tx<'_>, blob: u64) -> Result<()> {
    let header = t.get::<Blob>(&m::blob(blob))?;
    let Some(Blob { once: Some(letter), .. }) = header else { return Ok(()) };
    let going = t.scan::<Upload>(&m::uploads())?.iter().any(|(_, u)| u.blob == blob);
    let later = t.keys(&m::later_all())?.iter().any(|key| m::seq_of(key) == letter);
    if !going && !later {
        files::drop_blob(t, blob)?;
    }
    Ok(())
}

/// Chunks that have not made up a piece yet.
fn loose_chunks(t: &mut Tx<'_>, d: &Download) -> std::result::Result<(), DbError> {
    let here = (0u16..).zip(&d.have).filter(|(_, have)| **have);
    here.into_iter().try_for_each(|(i, _)| t.del(&m::chunk(d.blob, i)))
}

/// The shortest and the longest pause between two looks at the files.
const PAUSES: (Duration, Duration) = (Duration::from_secs(2), Duration::from_secs(60));
const CLEAN: Duration = Duration::from_secs(10);

pub(crate) async fn run(client: &Arc<Client>) {
    let mut fails = 0;
    loop {
        let woken = client.wake.notified();
        client.db.shrink();
        match step(client).await {
            Ok(true) => fails = 0,
            Ok(false) => {
                fails = 0;
                client.rest(woken, due(client).unwrap_or(PAUSES.1)).await;
            }
            // The disk may be full: the same chunks would be fetched again and again.
            Err(_) => {
                tokio::time::sleep((PAUSES.0 * (1 << fails)).min(PAUSES.1)).await;
                fails = (fails + 1).min(5);
            }
        }
    }
}

/// How long until the next transfer may go on. New ones wake us by themselves.
fn due(client: &Client) -> Result<Duration> {
    let goes = client.connected() || client.alone();
    let downs = client.db.scan::<Download>(&m::downloads())?.into_iter().map(|(_, d)| d);
    let all = client.db.scan::<Upload>(&m::uploads())?;
    let own = by_ourselves(client);
    let drops = client.live().drops.iter().filter(|f| own && is_free(f, &all)).map(|f| f.at).min();
    let ups = all.into_iter().map(|(_, u)| u);
    let ups = ups.filter(|u| goes && !u.left.is_empty() && !unsure(client, u)).map(|u| u.next_ms);
    let downs = downs.filter(|d| !d.held && goes && fits(client, d)).map(|d| d.next_ms);
    let left = |next: u64| Duration::from_millis(next.saturating_sub(now_ms()));
    let next = ups.chain(downs).min().map_or(PAUSES.1, left).clamp(PAUSES.0, PAUSES.1);
    Ok(drops
        .map_or(next, |at| next.min(at.saturating_duration_since(Instant::now()).max(PAUSES.0))))
}

/// The transfers whose turn it is. Those that share a place in a mailbox go one after another: the place is small, and
/// whole files are of more use than many begun ones. One that has to pause, say for want of room, does not hold up the
/// smaller ones behind it.
fn uploads(client: &Client, now: u64) -> Result<Vec<Upload>> {
    let book = client.book()?;
    let mut first: HashMap<u32, Upload> = HashMap::new();
    let turn = |u: &Upload| (u.left.len() == usize::from(count(u.size)), u.id);
    for (_, u) in client.db.scan::<Upload>(&m::uploads())? {
        if u.left.is_empty() || u.next_ms > now || unsure(client, &u) {
            continue;
        }
        let route = book.routes.get(&u.contact);
        let theirs = route.is_some_and(|r| r.place.mailbox.is_some());
        let own = book.mailbox.is_some() && (u.home || !theirs);
        // Whoever is here takes it directly: one that waits for a place must not hold it up.
        let near = !book.direct
            && route.is_some_and(|r| r.place.service.is_some())
            && client.live().peer(u.contact).answered();
        // Contacts are numbered from one.
        let place = if own && !near { 0 } else { u.contact };
        if first.get(&place).is_none_or(|now| turn(&u) < turn(now)) {
            first.insert(place, u);
        }
    }
    Ok(first.into_values().collect())
}

/// The mailbox answers again, or the network is back: what waited for that goes on.
pub(crate) fn upload_again(client: &Client, anew: bool) {
    let now = now_ms();
    let _ = client.db.write(|t| {
        for (key, mut u) in t.scan::<Upload>(&m::uploads())? {
            if !u.left.is_empty() && u.next_ms > now {
                u.next_ms = now;
                t.put(&key, &u)?;
            }
        }
        if anew {
            // Stories the person has asked for and that were looked for in vain: now they may be found.
            for (key, mut d) in t.scan::<Download>(&m::downloads())? {
                if d.story && d.held && d.next_ms > now {
                    d.next_ms = now;
                    t.put(&key, &d)?;
                }
            }
        }
        stories::again(t)
    });
}

/// Whether pieces may lie in a mailbox of ours. The letter may be in theirs all the same, if that had no room for them.
fn with_us(t: &Tx<'_>, u: &Upload) -> Result<bool> {
    let theirs = Contact::load(t, u.contact)?.is_some_and(|c| c.place.mailbox.is_some());
    Ok(u.home || u.turn > 0 || !theirs)
}

/// Our own mailbox has started anew: the pieces go there again, even if the letter about them lies elsewhere.
pub(crate) fn lost(t: &mut Tx<'_>) -> Result<()> {
    for (key, mut u) in t.scan::<Upload>(&m::uploads())? {
        // One that has never been in a mailbox has not gone round once.
        if u.round > 0 && with_us(t, &u)? {
            (u.left, u.round) = ((0..count(u.size)).collect(), u.round + 1);
            (u.next_ms, u.tries) = (0, 0);
            t.put(&key, &u)?;
        }
    }
    Ok(())
}

/// A file has left its mailbox: one refused there for want of room may fit now. Overnight its pause has grown to hours.
pub(crate) fn roomier(t: &mut Tx<'_>, gone: &Upload) -> Result<()> {
    let ours = with_us(t, gone)?;
    for (key, mut u) in t.scan::<Upload>(&m::uploads())? {
        let shared = u.contact == gone.contact || ours && with_us(t, &u)?;
        if shared && u.tries > 0 && !u.left.is_empty() {
            u.next_ms = 0;
            t.put(&key, &u)?;
        }
    }
    Ok(())
}

/// Without our own internet others carry the chunks: too much to ask of them for a big file or for a story.
fn fits(client: &Client, d: &Download) -> bool {
    d.size as usize <= SMALL && !d.story || !client.alone()
}

/// `true` if there was work and it is worth going on without a pause.
pub(crate) async fn step(client: &Client) -> Result<bool> {
    let downs = || client.db.scan::<Download>(&m::downloads());
    // The program was closed between the last chunk and the check of the whole: no need for a network.
    let now = now_ms();
    let whole = |d: &Download| d.next_ms <= now && !d.have.contains(&false);
    if let Some((_, d)) = downs()?.into_iter().find(|(_, d)| whole(d)) {
        later(client, d.blob, complete(client, d.blob))?;
        client.emit(d.news());
        return Ok(true);
    }
    if !client.connected() && !client.alone() {
        return Ok(false);
    }
    if let Some(file) = unwanted(client)? {
        // Not more than one after another: they may be many, after a chat is deleted.
        let _ = timeout(CLEAN, clean(client, &file.boxes, &file.key)).await;
        if file.again {
            let at = Instant::now() + client.options.pause * 4;
            client.live().drops.push(Unwanted { at, again: false, ..file });
        }
        return Ok(true);
    }
    // The sender showed up: their files no longer need to wait for the scheduled time.
    let arrived = std::mem::take(&mut client.live().arrived);
    let came = |d: &Download| arrived.contains(&d.contact);
    // The person has asked for this story, and now it may be found: its author is here or somewhere else, or we have a
    // network again.
    let anew =
        |d: &Download| d.story && client.connected() && (came(d) || d.held && d.next_ms <= now);
    if !arrived.is_empty() || downs()?.iter().any(|(_, d)| anew(d)) {
        let mut shown = false;
        client.db.write(|t| {
            for (key, mut d) in t.scan::<Download>(&m::downloads())? {
                let (came, anew) = (came(&d), anew(&d));
                if came {
                    (d.next_ms, d.tries) = (d.next_ms.min(now), 0);
                }
                if anew {
                    shown |= d.held;
                    (d.held, d.created_ms, d.tries) = (false, now, 0);
                }
                if came || anew {
                    t.put(&key, &d)?;
                }
            }
            Ok::<_, DbError>(())
        })?;
        if shown {
            client.emit(Event::Stories);
        }
    }
    let downs = downs()?.into_iter().map(|(_, d)| d);
    // The longest waiting transfer goes first: one stuck transfer does not hold up the others.
    let up = uploads(client, now)?.into_iter().min_by_key(|u| u.next_ms);
    let down =
        downs.filter(|d| d.next_ms <= now && !d.held && fits(client, d)).min_by_key(|d| d.next_ms);
    match (up, down) {
        (Some(u), d) if d.as_ref().is_none_or(|d| u.next_ms <= d.next_ms) => {
            upload(client, u).await
        }
        (_, Some(d)) => later(client, d.blob, download(client, d).await),
        _ => Ok(false),
    }
}

/// Without a network too the person learns in time that a story does not come. With one it is looked for first: other files
/// may have taken all the time. Returns when to look again.
pub(crate) fn give_up(client: &Client) -> Result<Option<u64>> {
    if client.connected() {
        return Ok(None);
    }
    let (now, mut next) = (now_ms(), None);
    let end = |d: &Download| d.created_ms.saturating_add(STORY_MS);
    let waits = |d: &Download| d.story && !d.held && d.have.contains(&false);
    for (key, d) in client.db.scan::<Download>(&m::downloads())? {
        if waits(&d) && end(&d) > now {
            next = Some(next.map_or(end(&d), |n: u64| n.min(end(&d))));
        } else if waits(&d) {
            client.db.write(|t| match t.get::<Download>(&key)? {
                Some(d) if waits(&d) && end(&d) <= now => {
                    t.put(&key, &Download { held: true, ..d })
                }
                _ => Ok(()),
            })?;
            client.emit(d.news());
        }
    }
    Ok(next)
}

/// Whether a file can be taken out of the mailboxes now. While its transfer is still there, the deletion is not written yet, or
/// it has failed: then the file is needed.
fn is_free(file: &Unwanted, all: &[(Vec<u8>, Upload)]) -> bool {
    all.iter().all(|(_, u)| u.key != file.key)
}

/// The network is there, and our requests go by it already: for a moment after it has come back they still go through people
/// nearby.
fn by_ourselves(client: &Client) -> bool {
    client.connected() && !client.alone()
}

/// The next file to take out of the mailboxes.
fn unwanted(client: &Client) -> Result<Option<Unwanted>> {
    if client.live().drops.is_empty() || !by_ourselves(client) {
        return Ok(None);
    }
    let all = client.db.scan::<Upload>(&m::uploads())?;
    let drops = &mut client.live().drops;
    let at = drops.iter().position(|f| f.at <= Instant::now() && is_free(f, &all));
    Ok(at.map(|at| drops.swap_remove(at)))
}

/// A download that fails by itself goes to the end of the queue, or it would hold all the others.
fn later<T>(client: &Client, blob: u64, done: Result<T>) -> Result<T> {
    if done.is_err() {
        client.db.write(|t| match t.get::<Download>(&m::download(blob))? {
            Some(d) => t.put(&m::download(blob), &Download { next_ms: now_ms() + 60_000, ..d }),
            None => Ok(()),
        })?;
    }
    done
}

/// Puts the chunks where the letter about the file landed: into the peer's mailbox, or without one into our own.
/// A peer with no internet of their own gets them carried straight to them: they will not come to us.
async fn upload(client: &Client, mut u: Upload) -> Result<bool> {
    if !client.db.has(&m::blob(u.blob))? {
        client.db.write(|t| t.del(&m::upload(u.id)))?;
        return Ok(true);
    }
    let book = client.book()?;
    let his = book.routes.get(&u.contact).and_then(|r| r.place.mailbox.as_ref());
    let person = book.routes.get(&u.contact).and_then(|r| r.place.service.zip(r.send.as_ref()));
    let person = person.map(|(at, q)| To::person(u.contact, at, q)).transpose()?;
    // Theirs, the one of ours that they know, the present one.
    let own = book.routes.get(&u.contact).and_then(|r| book.own_for(r)).or(book.mailbox.as_ref());
    let now = book.mailbox.as_ref().filter(|now| own != Some(*now));
    let mut all: Vec<_> = own.into_iter().chain(now).filter_map(|b| To::own(b).ok()).collect();
    let first = usize::from(u.home && his.is_some());
    all.splice(0..0, his.and_then(|b| To::mailbox(u.contact, b).ok()));
    let rests: Vec<_> = all.iter().map(|to| client.rests(to)).collect();
    u.turn = awake(u.turn, first, &rests);
    let place = (first + usize::from(u.turn)) % all.len().max(1);
    let mailbox = (place < all.len()).then(|| all.swap_remove(place));
    // We have no service, but they have one and are here: the mailbox may be full or away. In turn with it: they may not
    // have the letter about the file yet.
    let rests = mailbox.as_ref().is_some_and(|to| !client.rests(to).is_zero());
    let near = !book.direct
        && (rests || u.tries.is_multiple_of(2))
        && client.live().peer(u.contact).answered();
    let to = match (mailbox, person) {
        (None, person) => person.filter(|_| client.alone() || !book.direct),
        (_, Some(person)) if near && !client.alone() => Some(person),
        (mailbox, _) => mailbox,
    };
    let Some(to) = to else {
        // Nowhere to put them, and no need: we are online again, and they will take the file themselves.
        placed(client, &u, &u.left, &[], false)?;
        return Ok(true);
    };
    if !client.rests(&to).is_zero() {
        client.db.write(|t| match t.get::<Upload>(&m::upload(u.id))? {
            Some(now) if now.round == u.round => {
                // Asked again: it may have answered while we waited for the others to write.
                let next_ms = now_ms() + client.rests(&to).as_millis() as u64;
                t.put(&m::upload(u.id), &Upload { next_ms, tries: now.tries + 1, ..now })
            }
            _ => Ok(()),
        })?;
        return Ok(true);
    }
    // Refused the last time: one piece is enough to learn whether there is room now, and each costs traffic.
    let most = if u.tries > 0 { 1 } else { PARALLEL };
    let batch: Vec<u16> = u.left.iter().take(most).copied().collect();
    let alone = client.alone();
    let stands = |now: &Upload| now.round == u.round;
    let now = || client.db.get::<Upload>(&m::upload(u.id));
    let results = tokio::select! {
        biased;
        // Cancelled, or begun anew: what waits for its turn is of no use to anybody.
        () = client.until(|| now().is_ok_and(|now| !now.as_ref().is_some_and(stands))) => return Ok(true),
        results = join_all(batch.iter().map(|i| put(client, &to, &u, *i))) => results,
    };
    let failed: Vec<_> =
        batch.iter().zip(&results).filter(|(_, ok)| !**ok).map(|(b, _)| *b).collect();
    // Cut short because our own internet is back or has gone: that is no failure of theirs.
    let same = if alone { client.alone() } else { client.connected() };
    if failed.len() < batch.len() || same {
        placed(client, &u, &batch, &failed, to.is_mailbox())?;
    }
    Ok(true)
}

/// One that is silent now does not hold up the pieces while another mailbox works: the next turn with the shortest rest.
fn awake(turn: u8, first: usize, rests: &[Duration]) -> u8 {
    let turns = (0..rests.len()).map(|step| turn.wrapping_add(step as u8));
    turns.min_by_key(|turn| rests.get((first + usize::from(*turn)) % rests.len())).unwrap_or(turn)
}

/// Records an attempt: of `batch`, only `failed` did not land.
fn placed(client: &Client, u: &Upload, batch: &[u16], failed: &[u16], mailbox: bool) -> Result<()> {
    let mut done = 0;
    let finished = client.db.write(|t| {
        let (round, turn) = (u.round, u.turn);
        // The letter has gone again meanwhile, perhaps to another mailbox: this is about the former one.
        let now = t.get::<Upload>(&m::upload(u.id))?.filter(|u| u.round == round);
        let Some(mut u) = now else { return Ok(true) };
        // Failed ones go to the end: one bad chunk must not hold up the others.
        u.left.retain(|task| !batch.contains(task));
        u.left.extend(failed);
        let stuck = failed.len() == batch.len();
        u.tries = if stuck { u.tries + 1 } else { 0 };
        // Another mailbox may have room for it: they look into all of them.
        u.turn = turn.wrapping_add(u8::from(stuck && mailbox));
        let pause = if stuck { search_pause(u.tries) } else { 0 };
        u.next_ms = now_ms() + pause;
        // The entry stays until the acknowledgement: our service also serves chunks from it.
        t.put(&m::upload(u.id), &u)?;
        done = count(u.size).saturating_sub(u.left.len() as u16);
        if !u.left.is_empty() {
            return Ok::<_, ClientError>(false);
        }
        if std::mem::take(&mut u.owes) {
            t.put(&m::upload(u.id), &u)?;
            outbox::set_status(t, u.chat, u.message, |msg| {
                msg.unplaced = msg.unplaced.saturating_sub(1);
            })?;
        }
        Ok(true)
    })?;
    given(client, u, done);
    if finished {
        client.emit(Event::Messages(u.chat));
    }
    Ok(())
}

/// A chunk brought by the sender themselves. `false` means it did not fit.
pub(crate) fn take(client: &Client, blob: u64, index: u16, data: &[u8]) -> Result<bool> {
    let Some(d) = client.db.get::<Download>(&m::download(blob))? else { return Ok(false) };
    let Some(plain) = open_chunk(&d, index, data).filter(|_| !d.held) else { return Ok(false) };
    store_chunks(client, &d, &[(index, plain)])?;
    Ok(true)
}

async fn put(client: &Client, to: &To, u: &Upload, index: u16) -> bool {
    let (Ok(chunk), Ok(id)) = (chunk(client, u, index), to.chunk_id(&u.key)) else {
        return false;
    };
    let count = count(u.size);
    let request = Request::ChunkPut { ticket: *to.ticket, id, index, count, chunk };
    client.request(to, &request, || ()).await == Ok(Response::Empty)
}

/// The longest pause between two looks for a file.
pub(crate) const MAX_SEARCH_MS: u64 = 6 * 3_600_000;

/// No chunk yet: the sender is offline. For the first quarter of an hour ask at least once a minute, after that half as often
/// each time; if they show up themselves, we start at once.
pub(crate) fn search_pause(tries: u32) -> u64 {
    let soon = (5_000 << tries.min(4)).min(60_000);
    (soon << tries.saturating_sub(17).min(9)).min(MAX_SEARCH_MS)
}

/// Where the file may be: at the sender, in our mailbox or in theirs.
pub(crate) fn sources(client: &Client, d: &Download) -> Result<Vec<(To, bool)>> {
    let (book, contact) = (client.book()?, d.contact);
    let mut all = Vec::new();
    // If they did not answer just now, do not call them from here either: each such call takes up to a minute, and the
    // other files are waiting.
    // The person is waiting for a story: once in a search the author is called all the same, when the mailbox has nothing,
    // and again and again when a part of it has come.
    let once = d.story && (d.tries == 1 || d.have.contains(&true));
    let near = client.alone() || once || client.live().peer(contact).pause().is_zero();
    if let Some((at, queue)) = book.follows.get(&contact) {
        // There is also a pause between successful visits to a channel, but it is no obstacle for a file.
        if near || client.live().peer(contact).answered() {
            all.push((To::person(contact, *at, queue)?, false));
        }
        return Ok(all);
    }
    let Some(route) = book.routes.get(&contact) else { return Ok(all) };
    if let (true, Some(at), Some(queue)) = (near, route.place.service, &route.send) {
        all.push((To::person(contact, at, queue)?, false));
    }
    all.extend(boxes(client, contact, d.story)?);
    if client.alone() && !client.live().peer(contact).answered() {
        // Each question takes minutes there. A mailbox is always in its place, and the sender may be away.
        all.sort_by_key(|(_, mailbox)| !mailbox);
    }
    Ok(all)
}

/// The mailboxes where a file between us and this contact may lie: ours, also a former one, and theirs. Without `every`
/// those that are worth asking now.
pub(crate) fn boxes(client: &Client, contact: u32, every: bool) -> Result<Vec<(To, bool)>> {
    let book = client.book()?;
    // Through people nearby every silent mailbox would cost minutes, and a former one is often gone.
    let former = book.former.iter().filter(|_| every || !client.alone()).map(|old| &old.mailbox);
    let own = book.mailbox.iter().chain(former).map(To::own);
    let his = book.routes.get(&contact).and_then(|r| r.place.mailbox.as_ref());
    let all = own.chain(his.map(|b| To::mailbox(contact, b))).collect::<Result<Vec<_>>>()?;
    let works = |to: &To| every || client.rests(to).is_zero();
    Ok(all.into_iter().filter(works).map(|to| (to, true)).collect())
}

async fn download(client: &Client, d: Download) -> Result<bool> {
    let missing = (0u16..).zip(&d.have).filter(|(_, have)| !**have).map(|(i, _)| i);
    // Somebody waits for a story with the screen on. However long other files have taken, both its mailbox and its author
    // have time to answer: that takes the first two rounds.
    let time = match d.created_ms.saturating_add(STORY_MS).saturating_sub(now_ms()) {
        _ if d.story && d.tries < 2 => Duration::from_millis(STORY_MS),
        left if d.story => Duration::from_millis(left),
        _ => Duration::from_millis(GIVE_UP_MS),
    };
    let batch: Vec<u16> = missing.take(if time.is_zero() { 0 } else { PARALLEL }).collect();
    let mut all = sources(client, &d)?;
    // Mailboxes keep everything in memory, and big files never get there.
    all.retain(|(_, mailbox)| !mailbox || d.story || d.size as usize <= SMALL);
    let mut rest = Duration::MAX;
    if d.story {
        // It lies in the mailbox of its author, not in ours. The phone is asked only for what is not there.
        // Whether that mailbox answers is known here from the stories alone.
        all.retain(|(to, mailbox)| !mailbox || !to.is_ours());
        all.retain(|(to, mailbox)| {
            let left = if *mailbox { client.rests(&to.apart()) } else { Duration::ZERO };
            rest = if left.is_zero() { rest } else { rest.min(left) };
            left.is_zero()
        });
        all.sort_by_key(|(_, mailbox)| !mailbox);
    }
    let call = client.sets_out();
    // It never ends the search: the author may be resting and has not been called then.
    let first = d.tries == 0;
    let phone = Phone::default();
    let gets = join_all(batch.iter().map(async |i| {
        let got = timeout(time, get(client, &all, &d, *i, call, &phone)).await.unwrap_or(Ok(None));
        if let Ok(Some(_)) = got {
            // The batch is written to the database as a whole, but each chunk is visible at once.
            *client.live().arriving.entry(d.blob).or_default() += 1;
            // Of a big file the portions are enough.
            if d.size as usize <= SMALL {
                client.emit(d.news());
            }
        }
        got
    }))
    .await;
    // Otherwise the next batch would call them again. A letter may have been there meanwhile, and its pause counts.
    if phone.silent.into_inner()
        && !phone.gave.into_inner()
        && client.live().peer(d.contact).pause().is_zero()
    {
        let at = all.iter().find(|(_, mailbox)| !mailbox).map(|(to, _)| to.at);
        client.missed(d.contact, at, call);
    }
    let cut = gets.iter().any(Result::is_err);
    let found: Vec<_> = batch.iter().zip(gets).filter_map(|(i, c)| Some((*i, c.ok()??))).collect();
    if found.is_empty() {
        let shown = client.db.write(|t| {
            // While the request was running, the whole file could have arrived from a neighbor.
            let Some(mut now) = t.get::<Download>(&m::download(d.blob))? else { return Ok(false) };
            // Or a part of it, or he has moved to another contact: this answer is about the past.
            // Or the person has stopped it, or asked for it again.
            if now.have != d.have
                || now.contact != d.contact
                || now.key != d.key
                || now.created_ms != d.created_ms
                || now.held
            {
                return Ok(false);
            }
            let d = &mut now;
            if now_ms().saturating_sub(d.created_ms) > GIVE_UP_MS {
                forget(t, d.blob)?;
                if let Some(mut c) = Contact::load(t, d.contact)?
                    && cards::missed(t, &mut c, d.blob)?
                {
                    c.save(t)?;
                }
                outbox::set_status(t, d.chat, d.message, |msg| msg.status = MessageStatus::Failed)?;
                return Ok(true);
            }
            let pause = client.live().peer(d.contact).pause();
            if call.0 && !client.alone() {
                // Asked through people nearby, and the internet is back: it says nothing about the mailboxes.
                d.next_ms = now_ms();
            } else if cut && !client.connected() {
                // Our connection was lost, not the chunk: when it is back, go on soon. Somebody looks at the place of a story.
                // Those nearby are asked more and more rarely, but the way back to the internet must not wait for hours.
                let near = client.alone();
                let pause = if near { search_pause(d.tries).min(600_000) } else { 30_000 };
                d.next_ms = now_ms() + if d.story { 0 } else { pause };
                // A story has not been looked for yet then: it gets its first time once more, though its term may be near.
                d.tries = if d.story { 0 } else { d.tries + u32::from(near) };
            } else if all.is_empty() {
                // The sender has not been asked yet: ask when it is allowed to call.
                let pause = if pause.is_zero() { PAUSES.1 } else { pause }.min(rest);
                // There is no mailbox to wait for, and somebody waits for the story: its author is called at once.
                let pause =
                    if first && d.story && rest == Duration::MAX { Duration::ZERO } else { pause };
                d.next_ms = now_ms() + pause.as_millis() as u64;
                d.tries += u32::from(d.story);
            } else {
                // Two minutes are all a story has, and its mailbox may be back sooner than a file would be looked for.
                d.next_ms = now_ms() + search_pause(if d.story { d.tries.min(2) } else { d.tries });
                d.tries += 1;
            }
            if d.story {
                let late = d.created_ms.saturating_add(STORY_MS);
                // Looked for in vain, it is not looked for again until something changes. Our own network coming back is
                // such a change.
                d.held = late <= now_ms() && !first;
                let vain = d.held && client.connected();
                d.next_ms = if vain { u64::MAX } else { d.next_ms.min(late) };
            }
            t.put(&m::download(d.blob), d)?;
            Ok::<_, ClientError>(d.held)
        })?;
        // Otherwise the window has nothing to reread.
        if shown {
            client.emit(d.news());
        }
        return Ok(true);
    }
    store_chunks(client, &d, &found)?;
    // A story is for others too.
    if !d.story && client.db.get::<Download>(&m::download(d.blob))?.is_none() {
        // The other files do not wait long for this.
        let _ = timeout(CLEAN, clean(client, &all, &d.key)).await;
    }
    Ok(true)
}

/// The file is assembled: the space in the mailboxes can be given back. If that fails, it is freed when the term ends.
async fn clean(client: &Client, all: &[(To, bool)], key: &Key) {
    let drops = all.iter().filter(|(_, mailbox)| *mailbox).map(async |(to, _)| {
        if let Ok(id) = to.chunk_id(key) {
            let _ = client.request(to, &Request::ChunkDrop { id }, || ()).await;
        }
    });
    join_all(drops).await;
}

/// What the author's own phone has said while a batch of a story was asked for. It is not told piece by piece: a visit to
/// their mailbox that such a piece brings forward would say who has watched.
#[derive(Default)]
struct Phone {
    gave: AtomicBool,
    silent: AtomicBool,
}

/// `Ok(None)` means the chunk is nowhere yet, `Err` means nobody could be reached. `began`: how and when the
/// batch set out.
async fn get(
    client: &Client,
    all: &[(To, bool)],
    d: &Download,
    index: u16,
    began: (bool, Instant),
    phone: &Phone,
) -> Result<Option<Zeroizing<Vec<u8>>>> {
    let mut heard = false;
    for (i, (to, mailbox)) in all.iter().enumerate() {
        // Our internet has gone in the middle of it. Those nearby carry no stories.
        if d.story && client.alone() {
            return Err(ClientError::NoNetwork);
        }
        let id = to.chunk_id(&d.key)?;
        let (apart, request) = match to.ticket.first_chunk() {
            Some(pass) if *mailbox && d.story => {
                (Some(to.apart()), Request::StoryGet { owner: *pass, id, index })
            }
            _ => (None, Request::ChunkGet { id, index }),
        };
        let to = apart.as_ref().unwrap_or(to);
        // Nobody is left to ask after the last one: it gets all the time it needs.
        let called = AtomicBool::new(false);
        let due = client.live().peer(d.contact).pause().is_zero();
        let ask = client.request(to, &request, || called.store(true, Ordering::Relaxed));
        let reply = if i + 1 < all.len() && *mailbox && d.story {
            // It must leave time to call the author, and rests after that, unless only the calls of others took the time.
            let most = Duration::from_millis(STORY_MS / 4 * 3);
            timeout(most, ask).await.unwrap_or_else(|_| {
                if called.load(Ordering::Relaxed) {
                    client.heard(to, false);
                }
                Err(Failure::Unreachable)
            })
        } else if *mailbox || i + 1 == all.len() {
            ask.await
        } else {
            client.try_person(to, &request, || ()).await
        };
        match reply {
            // The mailbox could have slipped in garbage: then keep looking.
            Ok(Response::Record(data)) => {
                if let Some(plain) = open_chunk(d, index, &data) {
                    if !mailbox && d.story {
                        phone.gave.store(true, Ordering::Relaxed);
                    } else if !mailbox {
                        client.gave(d.contact);
                    }
                    return Ok(Some(plain));
                }
            }
            Ok(_) => heard = true,
            // Our own network has gone: what the others said before is not the whole answer.
            Err(_) if !client.connected() && !client.alone() => return Err(ClientError::NoNetwork),
            Err(_) if !mailbox && client.connected() && d.story => {
                // Called before its time for a story, it changes nothing for the letters.
                phone.silent.fetch_or(due, Ordering::Relaxed);
            }
            // Even if the mailbox has it: otherwise the next batch would call them again.
            Err(_) if !mailbox && client.connected() => {
                client.missed(d.contact, Some(to.at), began);
            }
            Err(_) => {}
        }
    }
    if heard { Ok(None) } else { Err(ClientError::NoNetwork) }
}

fn store_chunks(client: &Client, d: &Download, found: &[(u16, Zeroizing<Vec<u8>>)]) -> Result<()> {
    let stored = client.db.write(|t| add(t, d.blob, found));
    client.live().arriving.remove(&d.blob);
    if stored? {
        complete(client, d.blob)?;
    }
    // Only after the commit: on the event the client rereads the database at once.
    client.emit(d.news());
    Ok(())
}

/// Puts decrypted chunks in their places. `true` if nothing is missing any more.
pub(crate) fn add(t: &mut Tx<'_>, id: u64, found: &[(u16, Zeroizing<Vec<u8>>)]) -> Result<bool> {
    let Some(mut d) = t.get::<Download>(&m::download(id))? else { return Ok(false) };
    let (file, mut touched) = (files::key(t, id)?, Vec::new());
    for (i, plain) in found {
        let Some(have) = d.have.get_mut(usize::from(*i)).filter(|h| !**h) else { continue };
        *have = true;
        t.put_raw(&file, &m::chunk(id, *i), plain)?;
        touched.push(i / EACH);
    }
    if touched.is_empty() {
        return Ok(false);
    }
    touched.dedup();
    for index in touched {
        let first = index * EACH;
        let all = first..first.saturating_add(EACH).min(count(d.size));
        if !all.clone().all(|i| d.have.get(usize::from(i)) == Some(&true)) {
            continue;
        }
        // Whole pieces only: a chunk of its own would take a page twice its size.
        let mut piece = Zeroizing::new(Vec::with_capacity(PIECE));
        for i in all {
            piece.extend_from_slice(&t.raw(&file, &m::chunk(id, i))?.ok_or(DbError::Damaged)?);
            t.del(&m::chunk(id, i))?;
        }
        piece.truncate(d.size as usize - usize::from(index) * PIECE);
        t.put_raw(&file, &m::piece(id, index), &piece)?;
    }
    // A whole one is checked at once, whatever the clock says after a restart.
    let whole = !d.have.contains(&false);
    (d.tries, d.next_ms) = (0, if whole { 0 } else { now_ms() });
    if d.story {
        d.created_ms = now_ms();
    }
    t.put(&m::download(id), &d)?;
    Ok(whole)
}

/// Every chunk is here: checks the whole file and shows it.
fn complete(client: &Client, id: u64) -> Result<()> {
    let Some(d) = client.db.get::<Download>(&m::download(id))? else { return Ok(()) };
    // Outside the transaction: hashing a big file takes a second, and letters must not wait for it.
    let hash = client.hash_file(id, d.size)?;
    let theirs = client.db.get::<Contact>(&m::contact(d.contact))?;
    let sound = match theirs.and_then(|c| c.card.coming) {
        Some(face) if face.blob == id => is_face(&Zeroizing::new(client.read_file(id, 0, d.size)?)),
        _ => match client.db.get::<m::Message>(&m::message(d.chat, d.message))?.map(|m| m.body) {
            Some(Body::Media { kind, name, .. }) => client.sound(id, kind, &name)?,
            _ => true,
        },
    };
    let mut from = d.contact;
    let mut face = false;
    client.db.write(|t| {
        let Some(mut d) = t.get::<Download>(&m::download(id))? else { return Ok(()) };
        // They may have moved to another contact while we were counting.
        from = d.contact;
        let ok = hash == d.hash && sound;
        // What they meant to send, but not what it should be. It will not get better, and what is wrong with it is not their
        // business: the letter is confirmed like any other.
        let refused = hash == d.hash && !sound;
        let late = now_ms().saturating_sub(d.created_ms) > GIVE_UP_MS;
        if !ok && !refused && !late && t.has(&m::channel(d.chat))? {
            // All readers of the channel know the file key: one of them could have replaced a chunk, if they carried it to us.
            d.have.fill(false);
            d.next_ms = now_ms() + AGAIN_MS;
            return Ok(t.put(&m::download(id), &d)?);
        }
        if ok {
            t.del(&m::download(id))?;
            let header = t.get::<Blob>(&m::blob(id))?.ok_or(ClientError::NotFound)?;
            t.put(&m::blob(id), &Blob { hash: Some(hash), ..header })?;
        } else {
            // The sender damaged the file: a retry will not help, but they will not see "delivered" either.
            forget(t, id)?;
        }
        // The letter about a story was confirmed when it came.
        if let Some(mut c) = Contact::load(t, d.contact)?.filter(|_| !d.story) {
            face = cards::arrived(t, &mut c, id, ok)?;
            // Nobody waits for a photo of theirs that is damaged either: the letter is done with, and told so each time it comes.
            let done = face || refused;
            if done && !ok {
                t.put(&d.seen, &now_ms())?;
            }
            if ok || done {
                c.owe(d.id);
                c.save(t)?;
            }
        }
        outbox::set_status(t, d.chat, d.message, |msg| {
            if let Body::Media { ready, .. } = &mut msg.body {
                *ready = ok;
            }
            if !ok {
                msg.status = MessageStatus::Failed;
            }
        })
    })?;
    if !client.db.has(&m::download(id))? {
        client.live().acks.insert(from);
        client.wake.notify_waiters();
    }
    if face {
        client.emit(Event::Contacts);
    }
    Ok(())
}

/// «This file is over», said by the other side.
pub(crate) fn enough(
    client: &Client,
    t: &mut Tx<'_>,
    contact: u32,
    id: &MessageId,
    after: &mut crate::inbox::After,
) -> Result<()> {
    let mut found = false;
    // In a group the same person may write through another contact by now.
    let same = crate::groups::numbers(t, contact)?;
    for c in &same {
        if crate::stories::withdrawn(t, c.id, id)? {
            after.events.push(Event::Stories);
        }
    }
    // He was sending it to us.
    for (_, d) in t.scan::<Download>(&m::downloads())? {
        if d.id == *id && same.iter().any(|c| c.id == d.contact) {
            found = true;
            if !d.have.contains(&false) {
                // It is whole and is only being checked.
                continue;
            }
            forget(t, d.blob)?;
            outbox::set_status(t, d.chat, d.message, |msg| msg.status = MessageStatus::Cancelled)?;
            after.events.push(Event::Messages(d.chat));
        }
    }
    // Or we to him.
    let (mut gone, mut chats) = (Vec::new(), Vec::new());
    for c in &same {
        let (seqs, shown) = outbox::refused(client, t, c.id, id)?;
        gone.extend(seqs);
        chats.extend(shown);
    }
    if !found && gone.is_empty() {
        // It has overtaken the letter about the file, which will then start nothing, whichever way it comes. The one about a
        // story may come once more under another number.
        for c in &same {
            let seen = m::seen(&m::who(c.id, None), &t.name(id)?);
            if !t.has(&seen)? {
                t.put(&seen, &never())?;
            }
        }
    }
    after.gone.extend(gone);
    after.events.extend(chats.into_iter().map(Event::Messages));
    Ok(())
}

/// Tries a chunk handed over by a neighbor against all waiting downloads. Channel files are not carried this way, since
/// anyone who has the link could replace a chunk.
pub(crate) fn match_chunk(client: &Client, data: &[u8]) -> Result<bool> {
    let book = client.book()?;
    for (_, d) in client.db.scan::<Download>(&m::downloads())? {
        if d.held || d.story || book.follows.contains_key(&d.contact) || d.size as usize > SMALL {
            continue;
        }
        let missing = (0u16..).zip(&d.have).filter(|(_, have)| !**have).map(|(i, _)| i);
        for i in missing {
            if let Some(plain) = open_chunk(&d, i, data) {
                // The last piece is what the receipt will be for.
                if d.have.iter().filter(|have| !**have).count() == 1 {
                    client.hush(d.contact)?;
                }
                store_chunks(client, &d, &[(i, plain)])?;
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use msgr_net::store::record_id;

    use super::*;
    use crate::model::{MailTo, Outgoing, Payload};
    use crate::offline::parse_bundle;
    use crate::testkit::{bundle, friends, outbox as queued};

    #[test]
    fn a_missing_chunk_is_asked_for_every_minute_at_first_and_rarely_later() {
        let pauses: Vec<u64> = (0..40).map(search_pause).collect();
        assert!(pauses.is_sorted() && pauses[0] == 5_000);
        assert!(pauses[..16].iter().all(|p| *p <= 60_000));
        assert!(pauses[..16].iter().sum::<u64>() >= 12 * 60_000);
        assert_eq!(pauses[39], 6 * 3_600_000);
    }

    /// Named right after the last piece, it would tell the neighbour whose the file is.
    #[test]
    fn the_receipt_for_a_file_waits_for_its_time_too() {
        let (_dir, a, b) = friends("quiet-piece");
        a.send_media(1, vec![7; 100_000], Kind::Voice { ms: 5 }).unwrap();
        let mut pieces = parse_bundle(&a.export_bundle().unwrap()).unwrap();
        let letters: Vec<_> = pieces.extract_if(.., |r| r.kind == 1).collect();
        let last = pieces.split_off(pieces.len() - 1);
        let quiet = |all| {
            b.live().hush.clear();
            b.import_bundle(&bundle(all)).unwrap();
            b.live().hush.contains_key(&1)
        };
        assert!(quiet(&letters) && !quiet(&pieces) && quiet(&last));
        assert!(b.live().acks.contains(&1));
    }

    /// Nobody can fill the disk while the person is away: the rest waits for a look into the chat.
    #[test]
    fn what_was_not_asked_for_has_a_limit() {
        let (_dir, a, b) = friends("unasked");
        let part = UNASKED as usize / 2;
        // Only the letters: the pieces would have to be fetched.
        let letters = || {
            let mut all = parse_bundle(&a.export_bundle().unwrap()).unwrap();
            all.retain(|r| r.kind == 1);
            b.import_bundle(&bundle(&all)).unwrap();
        };
        for _ in 0..3 {
            a.send_media(1, vec![7; part], Kind::Voice { ms: 5 }).unwrap();
        }
        letters();
        let held = || b.messages(1, 10).unwrap().iter().map(|m| m.held).collect::<Vec<_>>();
        assert_eq!(held(), [false, false, true]);
        let last = b.messages(1, 10).unwrap()[2].seq;
        assert_eq!(
            b.arriving(1).unwrap().iter().filter(|m| m.held).map(|m| m.seq).collect::<Vec<_>>(),
            [last]
        );
        b.set_active(Some(1));
        a.send_media(1, vec![7; part], Kind::Voice { ms: 5 }).unwrap();
        letters();
        assert_eq!(held(), [false, false, true, false]);
        let start = |ms| {
            let blob = m::blobs();
            let blobs = b.db.keys(&blob).unwrap();
            let key = m::download(m::seq_of(&blobs[2]));
            let d: Download = b.db.get(&key).unwrap().unwrap();
            let was = d.created_ms;
            b.db.write::<_, DbError>(|t| t.put(&key, &Download { created_ms: ms, ..d })).unwrap();
            was
        };
        start(0);
        // Neighbours had brought a piece while it was held, and it was pushed out since.
        let lost = m::known(&b.db.name(&[9; 16]).unwrap());
        let known = m::Known { hash: [9; 16], kind: 3, seq: None, own: false, time_ms: now_ms() };
        b.db.write::<_, DbError>(|t| t.put(&lost, &known)).unwrap();
        b.hold_file(1, b.messages(1, 10).unwrap()[2].seq, false).unwrap();
        assert!(!held()[2], "asked for");
        assert!(!b.db.has(&lost).unwrap(), "it may come again");
        assert!(now_ms() - start(0) < 60_000, "and the time to look for it counts from now");
        // What an older attempt has not found does not end the new one.
        start(0);
        let third = m::download(m::seq_of(&b.db.keys(&m::blobs()).unwrap()[2]));
        let old: Download = b.db.get(&third).unwrap().unwrap();
        assert_eq!(old.created_ms, 0);
        b.hold_file(1, b.messages(1, 10).unwrap()[2].seq, false).unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(download(&b, old))
            .unwrap();
        assert!(b.messages(1, 10).unwrap()[2].status != MessageStatus::Failed);
        // One that starts by itself gives such pieces a chance too, if we meet its sender nearby.
        crate::testkit::change(&b, |c| c.near_day = crate::client::today());
        b.db.write::<_, DbError>(|t| t.put(&lost, &known)).unwrap();
        a.send_media(1, vec![7; 9_000], Kind::Voice { ms: 5 }).unwrap();
        letters();
        assert!(!b.db.has(&lost).unwrap());
    }

    #[test]
    fn a_silent_mailbox_does_not_hold_up_the_pieces() {
        let [now, soon, late] = [0, 30, 1800].map(Duration::from_secs);
        assert_eq!(awake(0, 0, &[now, now]), 0, "the order stays");
        assert_eq!(awake(1, 0, &[now, now]), 1);
        assert_eq!(awake(0, 0, &[late, now, now]), 1);
        assert_eq!(awake(0, 1, &[now, late]), 1, "counted from ours, where the letter lies");
        assert_eq!(awake(0, 0, &[late, soon]), 1, "all are silent: the one to be asked first");
        assert_eq!(awake(3, 0, &[]), 3);
    }

    /// Only our own network can take a file back: until then nothing wakes us for it.
    #[tokio::test]
    async fn a_file_taken_back_without_a_network_waits_in_silence() {
        let (_dir, a, _b) = friends("drop-alone");
        let file = || Unwanted {
            boxes: Vec::new(),
            key: zeroize::Zeroizing::new([7; 32]),
            at: Instant::now(),
            again: false,
        };
        a.live().drops.push(file());
        a.set_offline(true).unwrap();
        a.live().cut = true;
        assert!(a.alone() && unwanted(&a).unwrap().is_none());
        assert_eq!(due(&a).unwrap(), PAUSES.1);
        // The transfer is still there: its deletion is not written.
        a.send_media(1, vec![1; 100], m::Kind::Photo { width: 1, height: 1 }).unwrap();
        let all = a.db.scan::<Upload>(&m::uploads()).unwrap();
        let own = || Unwanted { key: all[0].1.key.clone(), ..file() };
        a.live().drops.push(own());
        let check = async {
            a.net.state().wait_for(|s| *s == msgr_net::net::State::Ready).await.unwrap();
            assert!(!is_free(&own(), &all));
            assert!(unwanted(&a).unwrap().is_none(), "it would be lost among people nearby");
            a.live().cut = false;
            assert!(unwanted(&a).unwrap().is_some_and(|f| f.key == file().key));
            assert!(unwanted(&a).unwrap().is_none());
            a.db.write(|t| t.del(&all[0].0)).unwrap();
            assert!(unwanted(&a).unwrap().is_some());
        };
        tokio::select! {
            () = a.net.run() => panic!(),
            () = check => {}
        }
    }

    /// The mailbox had no room for the second file for a whole night. In the morning they take the first one.
    #[test]
    fn room_in_a_mailbox_is_used_at_once() {
        let (_dir, a, _b) = friends("room");
        let send = || {
            a.send_media(1, vec![7; 9_000], Kind::Voice { ms: 5 }).unwrap();
            let (key, _) = queued(&a).into_iter().rfind(|(_, i)| i.upload.is_some()).unwrap();
            let (item, _) = a.db.write(|t| outbox::seal(t, m::seq_of(&key))).unwrap().unwrap();
            let sent = record_id(item.envelope.as_deref().unwrap());
            outbox::finish(&a, m::seq_of(&key), sent, outbox::At::Theirs).unwrap();
            item
        };
        let load =
            |i: &Outgoing| -> Upload { a.db.get(&m::upload(i.upload.unwrap())).unwrap().unwrap() };
        let (first, second) = (send(), send());
        let u = load(&first);
        placed(&a, &u, &u.left, &[], true).unwrap();
        for _ in 0..30 {
            let u = load(&second);
            placed(&a, &u, &u.left, &u.left, true).unwrap();
        }
        assert!(load(&second).next_ms > now_ms() + MAX_SEARCH_MS / 2);
        let Payload::Content { id, .. } = first.payload else { panic!() };
        a.db.write(|t| outbox::acknowledged(&a, t, 1, &[id])).unwrap();
        assert_eq!(load(&second).next_ms, 0);

        // Files for others share only our own mailbox, wherever the letters about them lie.
        let theirs = MailTo { at: [4; 32], ticket: Zeroizing::new([5; 48]) };
        crate::testkit::change(&a, |c| c.place.mailbox = Some(theirs));
        let twin = |t: &mut Tx<'_>| {
            Contact { id: 2, ..Contact::load(t, 1)?.unwrap() }.save(t)?;
            Ok::<_, ClientError>(())
        };
        a.db.write(twin).unwrap();
        for (gone, waits, again) in [(1, 1, true), (0, 1, false), (1, 0, false)] {
            let other = Upload { contact: 2, turn: waits, tries: 5, next_ms: 7, ..load(&second) };
            let woken = a.db.write::<_, ClientError>(|t| {
                t.put(&m::upload(other.id), &other)?;
                roomier(t, &Upload { turn: gone, home: false, ..u.clone() })?;
                Ok(t.get::<Upload>(&m::upload(other.id))?.unwrap().next_ms == 0)
            });
            assert_eq!(woken.unwrap(), again, "{gone} {waits}");
        }
        // They have no mailbox: whatever the letter says, the pieces lie with us.
        crate::testkit::change(&a, |c| c.place.mailbox = None);
        let other = Upload { contact: 2, turn: 1, tries: 5, next_ms: 7, ..load(&second) };
        a.db.write(|t| t.put(&m::upload(other.id), &other)).unwrap();
        a.db.write(|t| roomier(t, &Upload { turn: 0, home: false, ..u.clone() })).unwrap();
        assert_eq!(load(&second).next_ms, 0);
    }

    /// The letter about the file landed in the mailbox twice: the chunks are taken off the counter once.
    #[test]
    fn repeated_letter_does_not_count_the_file_twice() {
        let (_dir, a, _b) = friends("owes");
        a.send_media(1, vec![7; 40_000], Kind::Voice { ms: 5 }).unwrap();
        let (key, _) = queued(&a).into_iter().rfind(|(_, i)| i.upload.is_some()).unwrap();
        let unplaced = || a.messages(1, 1).unwrap()[0].unplaced;
        // The letter is also addressed to another one, to whom nothing was sent.
        let msg = a.messages(1, 1).unwrap()[0].seq;
        a.db.write(|t| outbox::set_status(t, 1, msg, |m| m.unplaced += 1)).unwrap();
        for left in [2, 1] {
            let (item, _) = a.db.write(|t| outbox::seal(t, m::seq_of(&key))).unwrap().unwrap();
            let sent = record_id(item.envelope.as_deref().unwrap());
            outbox::finish(&a, m::seq_of(&key), sent, outbox::At::Theirs).unwrap();
            assert_eq!(unplaced(), left);
            let u: Upload = a.db.get(&m::upload(item.upload.unwrap())).unwrap().unwrap();
            assert!(!u.left.is_empty());
            assert_eq!(a.status().waiting, usize::from(u.owes));
            for (mailbox, turn) in [(false, 0), (true, 1)] {
                placed(&a, &u, &u.left, &u.left, mailbox).unwrap();
                let now: Upload = a.db.get(&m::upload(u.id)).unwrap().unwrap();
                assert_eq!(now.turn, turn, "the next one, if this mailbox has not taken it");
            }
            placed(&a, &u, &u.left, &[], false).unwrap();
            assert_eq!(unplaced(), 1);
        }
    }
}
