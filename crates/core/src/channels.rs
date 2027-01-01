//! §13: channels. One writes, many read: the owner keeps a signed log on a separate service of their own, and readers
//! come for new records themselves.

use std::collections::HashSet;
use std::sync::Arc;

use futures_util::future::try_join_all;
use futures_util::stream::{FuturesUnordered, StreamExt};
use msgr_net::crypto::{
    Bytes, Digest, IDPK, Key, SIG, TAG, expand, h384, open, random, seal, verify,
};
use msgr_net::net::{Onion, onion};
use msgr_net::store::{CHUNK, Request, Response};
use msgr_net::text::{decode_link, encode_link};
use msgr_net::wire::{Reader, pad};
use zeroize::Zeroizing;

use crate::attachments::{self, File, chunk_id};
use crate::client::{Client, ClientError, Event, Result, clean_name, now_ms};
use crate::content::{Body as Wire, SPOT, STICKER, put_name, read_name};
use crate::db::Tx;
use crate::envelope::Queue;
use crate::groups::wipe;
use crate::identity::{Fingerprint, Identity, Seed, fingerprint};
use crate::model::{self as m, Body, Channel, Message, Upload};
use crate::network::{MAX_PAUSE, To};
use crate::styled::Styled;
use crate::{fading, files};

pub(crate) const PREFIX: &str = "msgrch:1:";
const NONCE: usize = 12;
/// The plaintext of a page: signature, record and zeros.
const PAGE: usize = CHUNK - NONCE - TAG;
/// A new reader gets this many of the latest records: they will not see earlier ones.
const HISTORY: u32 = 50;
/// Records at once: each one is 17 KB over the same circuit.
const BATCH: usize = 6;
/// How many times longer than the usual pause we wait between visits: while the channel is open and while it is not.
const OPEN: u32 = 4;
const QUIET: u32 = 60;

pub struct ChannelView {
    pub id: u32,
    /// Empty until at least one record has been read.
    pub name: String,
    /// We write to it.
    pub mine: bool,
    pub link: Zeroizing<String>,
    pub unread: u32,
    /// The last visit succeeded.
    pub online: bool,
    /// The log does not continue what we have already read: we read no further.
    pub broken: bool,
    pub pinned: bool,
    /// Hidden, and visible now only because its password was given.
    pub hidden: bool,
}

/// One record of the log, already without the signature.
#[derive(Clone, PartialEq, Eq)]
pub struct Post {
    pub number: u32,
    pub prev: Digest,
    pub time_ms: u64,
    /// The channel name: the latest one is in the last record.
    pub name: String,
    /// Text in one part or an attachment; this version does not show anything else.
    pub body: Wire,
}

impl Post {
    /// `kind[1] | number[4] | H of the previous[48] | time[8] | name | length[2] | data`.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let (kind, data) = match &self.body {
            Wire::Unknown => (0, Vec::new()),
            body => body.encode()?,
        };
        let mut out = vec![kind];
        out.extend(self.number.to_be_bytes());
        out.extend(&self.prev[..]);
        out.extend(self.time_ms.to_be_bytes());
        put_name(&mut out, &self.name);
        out.extend(u16::try_from(data.len()).map_err(|_| ClientError::TooLarge)?.to_be_bytes());
        out.extend(data);
        Ok(out)
    }

    /// A record and how many bytes it took.
    pub fn decode(raw: &[u8]) -> Result<(Self, usize)> {
        let mut r = Reader::new(raw);
        let (kind, number, prev, time_ms) = (r.u8()?, r.u32()?, Bytes(r.array()?), r.u64()?);
        let (name, len) = (read_name(&mut r)?, r.u16()?);
        let mut data = Reader::new(r.take(len.into())?);
        // The owner's signature under them is valid, so data we do not understand is a future version: reading must not stop
        // because of it.
        let body = match kind {
            1 | 3 | SPOT | STICKER => {
                Wire::read(kind, &[0; 16], &mut data).ok().filter(|_| data.end().is_ok())
            }
            _ => None,
        };
        // The first one is only the beginning.
        let body = body.filter(|b| number > 1 && !matches!(b, Wire::Text { parts: 2.., .. }));
        let body = body.unwrap_or(Wire::Unknown);
        Ok((Self { number, prev, time_ms, name, body }, raw.len() - r.rest().len()))
    }
}

/// The fingerprint is inside: a record of one channel will not fit another.
pub fn digest(print: &Fingerprint, raw: &[u8]) -> Digest {
    h384(&[b"msgr/v1/channel", &print[..], raw])
}

/// Signature and record. A copy of the last record also travels together with the public key, so the room for it is
/// without the key.
pub fn sign(own: &Identity, post: &Post) -> Result<(Vec<u8>, Digest)> {
    let raw = post.encode()?;
    let digest = digest(&own.fingerprint(), &raw);
    let mut out = own.sign("channel", &digest[..])?;
    out.extend(raw);
    if out.len() > PAGE - IDPK {
        return Err(ClientError::TooLarge);
    }
    Ok((out, digest))
}

fn page_key(read: &Key) -> Result<Key> {
    Ok(expand(&read[..], &[b"msgr/v1/channel/key"])?)
}

/// Closes a page for those who have the link. Page zero is the public key and the last record, the others are records by
/// their numbers.
pub fn seal_page(read: &Key, index: u32, plain: Vec<u8>, nonce: [u8; NONCE]) -> Result<Vec<u8>> {
    let page = seal(&*page_key(read)?, nonce, &index.to_be_bytes(), pad(plain, PAGE)?)?;
    Ok([&nonce[..], &page].concat())
}

fn unseal(read: &Key, index: u32, page: &[u8]) -> Result<Vec<u8>> {
    let (nonce, page) = page.split_first_chunk().ok_or(ClientError::BadInput)?;
    Ok(open(&*page_key(read)?, *nonce, &index.to_be_bytes(), page)?)
}

/// Checks the signature. Whether the record continues what was read is decided by `accept`.
fn check(public: &[u8; IDPK], signed: &[u8]) -> Result<(Post, Digest)> {
    let (sig, raw) = signed.split_at_checked(SIG).ok_or(ClientError::BadInput)?;
    let (post, len) = Post::decode(raw)?;
    if post.number == 0 || SIG + len > PAGE - IDPK {
        return Err(ClientError::BadInput);
    }
    let digest = digest(&fingerprint(public), raw.get(..len).unwrap_or_default());
    verify(public, "channel", &digest[..], sig)?;
    Ok((post, digest))
}

pub type Public = Box<[u8; IDPK]>;

/// Page zero: the channel key from the link and the last record.
pub fn open_head(read: &Key, print: &Fingerprint, page: &[u8]) -> Result<(Public, Post, Digest)> {
    let page = unseal(read, 0, page)?;
    let (public, signed) = page.split_first_chunk().ok_or(ClientError::BadInput)?;
    if fingerprint(public) != *print {
        return Err(ClientError::BadInput);
    }
    let (post, digest) = check(public, signed)?;
    Ok((Box::new(*public), post, digest))
}

pub fn open_page(
    read: &Key,
    public: &[u8; IDPK],
    number: u32,
    page: &[u8],
) -> Result<(Post, Digest)> {
    let (post, digest) = check(public, &unseal(read, number, page)?)?;
    if post.number == number { Ok((post, digest)) } else { Err(ClientError::BadInput) }
}

/// From one seed: the channel identity, the key of its service and the read key. It is not connected to our identity.
pub fn owner(seed: &Key) -> Result<Identity> {
    let seed = expand(&seed[..], &[b"msgr/v1/channel/id"])?;
    Ok(Identity::from_seed(&Seed::from_bytes(&seed))?)
}

pub fn service(seed: &Key) -> Result<Key> {
    Ok(expand(&seed[..], &[b"msgr/v1/channel/service"])?)
}

pub fn reading(seed: &Key) -> Result<Key> {
    Ok(expand(&seed[..], &[b"msgr/v1/channel/read"])?)
}

pub fn link(at: &Onion, print: &Fingerprint, read: &Key) -> Zeroizing<String> {
    encode_link(PREFIX, Zeroizing::new([&at[..], &print[..], &read[..]].concat()))
}

fn new_id(t: &mut Tx<'_>) -> Result<u32> {
    u32::try_from(t.next(m::CONTACT_COUNTER)?).map_err(|_| ClientError::TooLarge)
}

impl Client {
    /// A new channel: only we can write to it, and only while this database is alive.
    pub fn create_channel(&self, name: &str) -> Result<u32> {
        let name = clean_name(name)?;
        let seed: Key = Zeroizing::new(random()?);
        let read = reading(&seed)?;
        let (at, print) = (onion(&service(&seed)?), owner(&seed)?.fingerprint());
        let id = self.db.write(|t| {
            let id = new_id(t)?;
            let c = Channel { seed: Some(seed), name, ..Channel::new(id, at, print, read) };
            // The first record says nothing: the reader learns the name from it.
            append(self, t, c, Wire::Unknown)?;
            Ok::<_, ClientError>(id)
        })?;
        self.emit(Event::Contacts);
        self.reread();
        Ok(id)
    }

    /// Subscribing by a link. The owner does not learn who we are: only that someone came.
    pub fn follow_channel(&self, link: &str) -> Result<u32> {
        let raw = decode_link(PREFIX, link)?;
        let mut r = Reader::new(&raw);
        let (at, print, read) = (r.array()?, Bytes(r.array()?), Zeroizing::new(r.array()?));
        r.end()?;
        let id = self.db.write(|t| {
            // Of a hidden subscription not a word: there will be a second one.
            let shelf = self.shelf()?;
            let same = |c: &Channel| c.at == at && c.print == print && !shelf.veiled(c.id);
            let all = t.scan::<Channel>(&m::channels())?;
            if let Some((_, c)) = all.into_iter().find(|(_, c)| same(c)) {
                return Ok(c.id);
            }
            let id = new_id(t)?;
            t.put(&m::channel(id), &Channel::new(id, at, print, read))?;
            Ok::<_, ClientError>(id)
        })?;
        self.emit(Event::Contacts);
        self.reread();
        Ok(id)
    }

    /// A channel link differs from an invitation from the very first letters.
    pub fn is_channel(link: &str) -> bool {
        // Wrapped by a mail program, it may be broken anywhere.
        link.chars().filter(|c| !c.is_whitespace()).take(PREFIX.len()).eq(PREFIX.chars())
    }

    pub fn channels(&self) -> Result<Vec<ChannelView>> {
        // First: a hidden one that is being deleted must not look like an open one.
        let shelf = self.shelf()?;
        let all = self.db.scan::<Channel>(&m::channels())?;
        let mut live = self.live();
        let view = |(_, c): (Vec<u8>, Channel)| ChannelView {
            link: link(&c.at, &c.print, &c.read),
            online: live.peer(c.id).answered(),
            mine: c.seed.is_some(),
            id: c.id,
            name: c.name,
            unread: c.unread,
            broken: c.broken,
            pinned: shelf.pinned(c.id),
            hidden: shelf.hidden(c.id),
        };
        Ok(all.into_iter().filter(|(_, c)| !shelf.veiled(c.id)).map(view).collect())
    }

    /// Unsubscribe, and for our own channel it is the end: readers will not find it anymore.
    pub fn remove_channel(&self, id: u32) -> Result<()> {
        self.drop_channel(id, false)
    }

    /// Of the `hidden` ones or of those in sight: see `stands`.
    pub(crate) fn drop_channel(&self, id: u32, hidden: bool) -> Result<()> {
        self.db.write(|t| {
            self.stands(id, hidden)?;
            wipe(t, id)?;
            for (key, u) in t.scan::<Upload>(&m::uploads())? {
                if u.chat == id {
                    t.del(&key)?;
                    // Its post may have been deleted from the chat alone.
                    files::drop_blob(t, u.blob)?;
                }
            }
            for key in [m::pages(id), m::seen_by(&m::who(id, None))] {
                for key in t.keys(&key)? {
                    t.del(&key)?;
                }
            }
            Ok::<_, ClientError>(t.del(&m::channel(id))?)
        })?;
        self.live().peers.remove(&id);
        self.emit(Event::Contacts);
        self.reread();
        Ok(())
    }
}

/// A message to our channel. It, the file and the log record land in the database together or not at all.
pub(crate) fn publish(
    client: &Client,
    t: &mut Tx<'_>,
    c: Channel,
    seq: u64,
    body: Body,
) -> Result<()> {
    let wire = match &body {
        Body::Text(text) if !text.is_empty() => {
            Wire::Text { part: 0, parts: 1, bytes: text.raw().into() }
        }
        Body::Spot(spot) => Wire::Spot(*spot),
        Body::Sticker(sticker) => Wire::Sticker(sticker.clone()),
        // Its readers are many, and the key stays in the journal: nothing to vanish.
        Body::Media { kind, blob, name, once: false, .. } => {
            let u = File::new(t, seq, *kind, *blob, name)?.send(t.next(m::COUNTER)?, c.id, c.id)?;
            t.put(&m::upload(u.id), &u)?;
            Wire::Media(m::media_content(&u))
        }
        _ => return Err(ClientError::BadInput),
    };
    let id = c.id;
    let time_ms = append(client, t, c, wire)?;
    Ok(t.put(&m::message(id, seq), &Message::new(seq, time_ms, body, None))?)
}

/// The next record of the log; returns its time.
fn append(client: &Client, t: &mut Tx<'_>, mut c: Channel, body: Wire) -> Result<u64> {
    let own = owner(c.seed.as_ref().ok_or(ClientError::ReadOnly)?)?;
    // The number travels in a request as two bytes.
    if c.last >= u16::MAX.into() {
        return Err(ClientError::TooLarge);
    }
    let (number, prev, time_ms) = (c.last + 1, c.hash, client.mark(c.id)?.time_ms);
    let (signed, digest) = sign(&own, &Post { number, prev, time_ms, name: c.name.clone(), body })?;
    let head = [&own.public()[..], &signed].concat();
    t.put(&m::page(c.id, 0), &seal_page(&c.read, 0, head, random()?)?)?;
    t.put(&m::page(c.id, number), &seal_page(&c.read, number, signed, random()?)?)?;
    (c.last, c.hash) = (number, digest);
    t.put(&m::channel(c.id), &c)?;
    Ok(time_ms)
}

/// A page of the log for someone who came for it.
pub(crate) fn page(client: &Client, id: u32, index: u16) -> Option<Vec<u8>> {
    client.db.get(&m::page(id, index.into())).ok()?
}

// --- reader ---

/// Visits the channels we are subscribed to.
pub(crate) async fn run(client: &Arc<Client>) {
    // Each on its own: a silent channel does not hold up the others.
    let (mut visits, mut busy) = (FuturesUnordered::new(), HashSet::new());
    loop {
        let woken = client.wake.notified();
        let online = client.connected() || client.alone();
        let all = client.db.scan::<Channel>(&m::channels()).unwrap_or_default().into_iter();
        let all = all.map(|(_, c)| c).filter(|c| online && c.seed.is_none() && !c.broken);
        let mut wait = MAX_PAUSE;
        for c in all {
            if busy.contains(&c.id) {
                continue;
            }
            let (id, pause) = (c.id, client.live().peer(c.id).pause());
            if !pause.is_zero() {
                wait = wait.min(pause);
                continue;
            }
            busy.insert(id);
            visits.push(async move {
                visit(client, c).await;
                id
            });
        }
        tokio::select! {
            Some(id) = visits.next() => {
                busy.remove(&id);
            }
            () = client.rest(woken, wait) => {}
        }
    }
}

async fn visit(client: &Client, c: Channel) {
    let (id, call) = (c.id, client.sets_out());
    if read(client, c).await.is_err() {
        return client.missed(id, None, call);
    }
    client.reached(id);
    let often = client.live().active.contains(&id);
    client.come_back(id, if often { OPEN } else { QUIET });
}

/// Takes everything new. Each batch is saved together with the number of the last record.
async fn read(client: &Client, c: Channel) -> Result<()> {
    let (to, carried) = (To::person(c.id, c.at, &Queue::new(c.read.clone()))?, client.alone());
    let id = chunk_id(&c.read, &c.at)?;
    let get = async |index: u32| {
        // Numbers are not larger than u16::MAX: the owner does not write beyond that.
        let index = u16::try_from(index).map_err(|_| ClientError::TooLarge)?;
        match client.request(&to, &Request::ChunkGet { id, index }, || ()).await {
            Ok(Response::Record(page)) => Ok(page),
            _ => Err(ClientError::NoNetwork),
        }
    };
    let (public, last, digest) = open_head(&c.read, &c.print, &get(0).await?)?;
    // There are no such numbers, and the list of missing ones would take all the memory.
    if last.number > u16::MAX.into() {
        return Err(ClientError::BadInput);
    }
    if last.number < c.last && (carried || client.alone()) {
        // Whoever carried it could have slipped in an old head: that is signed too. We believe this only from the service.
        return Ok(());
    }
    if last.number <= c.last {
        return if last.number == c.last && digest == c.hash {
            Ok(())
        } else {
            // The owner has fewer records now, or a different one lies at the same place.
            accept(client, c.id, None).map(drop)
        };
    }
    let first =
        if c.last == 0 { last.number.saturating_sub(HISTORY - 1).max(1) } else { c.last + 1 };
    let numbers: Vec<u32> = (first..last.number).collect();
    for batch in numbers.chunks(BATCH) {
        let one = async |number: &u32| open_page(&c.read, &public, *number, &get(*number).await?);
        if !accept(client, c.id, Some(try_join_all(batch.iter().map(one)).await?))? {
            return Ok(());
        }
    }
    accept(client, c.id, Some(vec![(last, digest)])).map(drop)
}

/// Saves the checked records if they continue what was read. `None`: it is already clear that they do not.
/// Returns whether there is any point in reading on.
fn accept(client: &Client, id: u32, posts: Option<Vec<(Post, Digest)>>) -> Result<bool> {
    let goes_on = client.db.write(|t| {
        // The person could have unsubscribed while we were reading.
        let Some(mut c) = t.get::<Channel>(&m::channel(id))? else { return Ok(false) };
        c.broken |= posts.is_none();
        for (post, digest) in posts.into_iter().flatten() {
            let goes_on = match c.last {
                // A new reader begins with one of the latest.
                0 => post.number > 1 || post.prev == Bytes([0; 48]),
                last => post.number == last + 1 && post.prev == c.hash,
            };
            if c.broken || !goes_on {
                c.broken = true;
                break;
            }
            (c.last, c.hash, c.name) = (post.number, digest, post.name.clone());
            c.unread += u32::from(show(t, id, post, &digest)?);
        }
        t.put(&m::channel(id), &c)?;
        Ok::<_, ClientError>(!c.broken)
    })?;
    // Chunks of a new file could already have come through people nearby.
    client.live().recheck = true;
    // The post may have brought a file, and transfers sleep until there is one.
    client.wake.notify_waiters();
    client.emit(Event::Contacts);
    client.emit(Event::Messages(id));
    Ok(goes_on)
}

/// Puts a record into the chat. `false` means there is nothing to show.
fn show(t: &mut Tx<'_>, id: u32, post: Post, digest: &Digest) -> Result<bool> {
    let body = match post.body {
        Wire::Text { bytes, .. } => match String::from_utf8(bytes) {
            Ok(text) => Body::Text(Styled::read(&text)),
            Err(_) => return Ok(false),
        },
        Wire::Spot(spot) => Body::Spot(spot),
        Wire::Sticker(sticker) => Body::Sticker(sticker),
        Wire::Media(media) if !media.once => {
            let mut letter = [0; 16];
            letter.copy_from_slice(digest.0.split_at(16).0);
            let seen = m::seen(&m::who(id, None), &t.name(&letter)?);
            // Unacceptable size: the message is lost, but the log goes on.
            match attachments::start_download(t, id, id, letter, seen, media) {
                Ok(body) => body,
                Err(ClientError::TooLarge) => return Ok(false),
                Err(e) => return Err(e),
            }
        }
        _ => return Ok(false),
    };
    // For an attachment the message number is already taken together with the file number.
    let seq = if let Body::Media { blob, .. } = body { blob } else { t.next(m::COUNTER)? };
    t.put(&m::message(id, seq), &Message::new(seq, post.time_ms.min(now_ms()), body, None))?;
    fading::unread(t, id, seq)?;
    Ok(true)
}

#[cfg(test)]
mod tests;
