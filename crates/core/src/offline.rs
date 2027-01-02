//! §11: exchange without the internet. A file, the local network and Bluetooth carry the same records.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use futures_util::stream::{FuturesUnordered, StreamExt};
use msgr_net::crypto::{Key, open, random, seal, short_hash};
use msgr_net::hpke;
use msgr_net::link::{Failure, forward};
use msgr_net::store::{CHUNK, ENVELOPE, Request};
use msgr_net::wire::Reader;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, split};

use crate::client::{Client, ClientError, Event, Live, Result, now_ms, today};
use crate::db::{Db, DbError, Tx};
use crate::envelope::Queue;
use crate::files::SMALL;
use crate::media::read_most;
use crate::model::{self as m, Contact, Foreign, Known, Outgoing, Place, Share, Upload};
use crate::nearby::{Near, PeerId};
use crate::network::To;
use crate::{attachments, errand, inbox, outbox};

const FILE_MAGIC: &[u8; 6] = b"MSGRB1";
const STREAM_MAGIC: &[u8; 6] = b"MSGRS1";
const MAX_RECORDS: usize = 32_768;
/// So many times in one conversation we ask what has become new.
const MAX_ROUNDS: usize = 8;
/// How much we keep to carry: letters and pieces of attachments each have a place of their own, or a
/// few photos would leave a crowd without letters.
const MAX_LETTERS: u64 = if cfg!(test) { 1 << 20 } else { 16 << 20 };
const MAX_CHUNKS: u64 = 3 * MAX_LETTERS;
const MAX_FOREIGN: u64 = MAX_LETTERS + MAX_CHUNKS;
/// So many bytes of letters one conversation adds: whoever wants to fill our place with garbage has to
/// come many times.
const LETTERS: usize = 1 << 20;
/// A neighbour may always bring so much.
const LEAST: usize = 64 << 10;
const KEEP_MS: u64 = 7 * 86_400_000;
/// Remembered longer than kept, or two neighbours would give a letter back to each other forever.
const REMEMBER_MS: u64 = KEEP_MS + 86_400_000;
/// So many hashes are remembered: all of them are to fit into one list.
const MAX_KNOWN: usize = if cfg!(test) { 1000 } else { 24_000 };
const RELAY_MS: u64 = 86_400_000;
/// An envelope older than an hour is encrypted anew: the conversation may have gone two epochs ahead (§9).
/// Then twice as long each time: every new copy of a letter takes a place at everybody around.
const RESEAL_MS: u64 = 3_600_000;
const FRAME: usize = 32 * 1024;
const IDLE: Duration = Duration::from_secs(20);

/// How much of others' data we let through our internet in a day.
/// shortcut: one limit for all, offer a choice when there are phones with metered traffic.
pub const SHARE_DAILY: u64 = 200 << 20;
const SHARE_PARALLEL: usize = 6;
const LOOK: Duration = Duration::from_secs(60);
/// The addressee was not found: we take the letter with us, but call them in half an hour, then in an hour and after that every
/// four. Invented addresses will not eat up the whole daily limit.
const AGAIN: Duration = Duration::from_secs(1800);

fn again(at: Instant, tries: u32) -> bool {
    at.elapsed() >= AGAIN * (1 << tries.saturating_sub(1).min(3))
}

pub(crate) type Hash = [u8; 16];

#[derive(Clone)]
pub struct Record {
    pub(crate) kind: u8,
    pub(crate) data: Vec<u8>,
}

impl Record {
    fn size(kind: u8) -> Option<usize> {
        match kind {
            1 => Some(ENVELOPE),
            2 => errand::size(errand::ASK_S),
            3 => Some(CHUNK),
            _ => errand::size(kind),
        }
    }

    pub(crate) fn hash(&self) -> Hash {
        short_hash(&[&[self.kind], &self.data])
    }

    fn read(r: &mut Reader<'_>) -> crate::Result<Self> {
        let kind = r.u8()?;
        let size = Self::size(kind).ok_or(crate::Error::Format)?;
        let data = r.take(size)?.to_vec();
        // An errand for somebody's internet has to be a closed request: an open one would make them ask a service
        // something in their own name.
        let closed = |frame: &[u8]| {
            frame.first().and_then(|op| Request::size(*op).ok()) == Some(frame.len())
        };
        if matches!(kind, 2 | errand::ASK_S | errand::ASK_L) && !data.get(32..).is_some_and(closed)
        {
            return Err(crate::Error::Format);
        }
        Ok(Self { kind, data })
    }
}

/// What a neighbour may lack. Attachments and carried letters, tens of megabytes of them, are read
/// only when they are given: conversations go on with several people at once.
struct Offer {
    kind: u8,
    hash: Hash,
    from: Source,
}

enum Source {
    Ready(Vec<u8>),
    /// Our letter with this number in the queue.
    Own(u64, Vec<u8>),
    /// A chunk of our own attachment.
    Chunk(Arc<Upload>, u16),
    Carried(u64),
}

/// To name everything is dear when there are thousands of letters, and in a crowd almost all of them
/// are the same: each part of the list is first compared by its sum.
/// The key is new in each conversation: nobody can choose records that make two lists look the same.
type Sums = [[u8; 8]; 256];

fn sums<'a>(key: &Key, all: impl IntoIterator<Item = &'a Hash>) -> Sums {
    let mut out = [[0; 8]; 256];
    for hash in all {
        if let Some(sum) = out.get_mut(shelf(hash)) {
            let mixed = u64::from_be_bytes(short_hash(&[&key[..], hash]));
            *sum = (u64::from_be_bytes(*sum) ^ mixed).to_be_bytes();
        }
    }
    out
}

fn shelf(hash: &Hash) -> usize {
    hash.first().copied().unwrap_or(0).into()
}

/// Where a record of this kind is kept, what counts its size and how much fits.
fn place(kind: u8) -> (u8, &'static [u8], u64) {
    if kind == 3 { (1, m::CHUNKS_SIZE, MAX_CHUNKS) } else { (0, m::LETTERS_SIZE, MAX_LETTERS) }
}

fn carried_key(kind: u8, seq: u64) -> Vec<u8> {
    m::foreign(place(kind).0, seq)
}

/// Records to be taken out. The limit applies while they are collected: there may be very many attachments.
#[derive(Default)]
struct Bundle {
    letters: Vec<Offer>,
    /// Pieces of attachments, apart: however many there are, letters do not wait behind them.
    parts: Vec<Offer>,
}

impl Bundle {
    fn push(&mut self, kind: u8, hash: Hash, from: Source) {
        let to = if kind == 3 { &mut self.parts } else { &mut self.letters };
        if to.len() < MAX_RECORDS / 2 {
            to.push(Offer { kind, hash, from });
        }
    }

    fn own(&mut self, seq: u64, kind: u8, data: Vec<u8>) {
        self.push(kind, short_hash(&[&[kind], &data]), Source::Own(seq, data));
    }
}

/// What an exchange gave: our own records received, others' taken to carry, given to the neighbor.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    pub own: usize,
    pub carried: usize,
    pub given: usize,
}

pub(crate) fn forget_old(db: &Db) -> std::result::Result<(), DbError> {
    let now = now_ms();
    db.write(|t| {
        let mut all = t.scan::<Known>(&m::known_all())?;
        // The clock was ahead and has been put right.
        for (key, k) in all.iter_mut().filter(|(_, k)| k.time_ms > now + RELAY_MS) {
            k.time_ms = now;
            t.put(key, k)?;
        }
        // Of those that are not here any more only the latest are remembered.
        all.sort_by_key(|(_, k)| (k.seq.is_some(), k.time_ms));
        let extra = all.len().saturating_sub(MAX_KNOWN);
        for (n, (key, k)) in all.into_iter().enumerate() {
            let keep = if k.kind == 2 { RELAY_MS } else { KEEP_MS };
            if let Some(seq) = k.seq
                && k.time_ms + keep < now
            {
                drop_foreign(t, &carried_key(k.kind, seq))?;
            }
            if k.time_ms + REMEMBER_MS < now || n < extra && k.seq.is_none() {
                t.del(&key)?;
            }
        }
        Ok(())
    })
}

/// What we carry: a letter to carry from the database, or an errand that is waiting right now.
type Load = (Option<Vec<u8>>, Record);

/// Runs others' errands through our internet, if the person allowed it. Each has a place of its own: an invented address holds
/// only its own.
pub(crate) async fn serve(client: &Client) {
    let mut letters = Vec::new();
    let mut looked: Option<Instant> = None;
    let mut tried: HashMap<Vec<u8>, (Instant, u32)> = HashMap::new();
    // The day on which the limit has already run out.
    let mut dry = 0;
    let mut taken: HashSet<Hash> = HashSet::new();
    let mut work = FuturesUnordered::new();
    loop {
        let woken = client.wake.notified();
        if barred(client) {
            // What has not left yet stays here.
            work.clear();
            taken.clear();
        }
        if !allowed(client) || dry == today() {
            letters.clear();
            // Nothing is looked through now, so nothing has to wake us for it.
            looked = None;
        } else if letters.is_empty() && looked.is_none_or(|at| at.elapsed() > LOOK) {
            // The list itself is long: it is not read again for every packet.
            tried.retain(|_, (at, _)| at.elapsed() < Duration::from_millis(RELAY_MS));
            let all = client.db.scan::<Known>(&m::known_all()).unwrap_or_default().into_iter();
            letters = all
                .filter(|(_, k)| k.kind == 2 && !k.own && k.time_ms + RELAY_MS > now_ms())
                .filter_map(|(_, k)| Some(carried_key(2, k.seq?)))
                .filter(|key| tried.get(key).is_none_or(|(at, n)| again(*at, *n)))
                .collect();
            // In no order, or a heap of garbage brought last would always go first.
            letters.sort_by_cached_key(|_| random::<8>().unwrap_or_default());
            looked = Some(Instant::now());
        }
        while allowed(client) && dry != today() && work.len() < SHARE_PARALLEL {
            // Errands are waiting right now, while letters to carry can wait up to a day.
            let errands = client.errands.waiting(SHARE_PARALLEL).into_iter();
            let errand = errands.map(|r| (None, r)).find(|(_, r)| !taken.contains(&r.hash()));
            let letter = || loop {
                let key = letters.pop()?;
                // It may have been delivered or pushed out meanwhile.
                if let Ok(Some(f)) = client.db.get::<Foreign>(&key) {
                    break Some((Some(key), Record { kind: f.kind, data: f.data }));
                }
            };
            let Some(load) = errand.or_else(letter) else { break };
            let size = load.1.data.len() as u64;
            if !spend(client, size, false) {
                // The disk may have refused, or the person has just forbidden it: that is not for the whole day.
                let over = |s: Share| s.on && s.day == today() && s.bytes + size > SHARE_DAILY;
                if client.share().is_ok_and(over) {
                    dry = today();
                }
                break;
            }
            match &load.0 {
                // We mark at once: while the letter is on the way, the database may be read again.
                Some(key) => {
                    let (at, tries) = tried.entry(key.clone()).or_insert((Instant::now(), 0));
                    (*at, *tries) = (Instant::now(), *tries + 1);
                }
                None => {
                    taken.insert(load.1.hash());
                }
            }
            work.push(bring(client, load));
        }
        tokio::select! {
            Some((hash, reply)) = work.next() => {
                taken.remove(&hash);
                // Its size was not known before. At once: the program may be closed.
                spend(client, reply, true);
            }
            // Whatever allows it or brings something wakes us as well, and only the next look at the letters comes by itself.
            () = client.rest(woken, looked.map_or(LOOK, |at| LOOK.saturating_sub(at.elapsed())).max(Duration::from_secs(2))) => {}
        }
    }
}

/// Returns the size of the answer.
async fn bring(client: &Client, (key, r): Load) -> (Hash, u64) {
    let hash = r.hash();
    let Some((at, frame)) = r.data.split_first_chunk::<32>() else { return (hash, 0) };
    let road = async {
        let reply = forward(&client.net, at, frame).await;
        if key.is_none() && reply == Err(Failure::Unreachable) && allowed(client) {
            // A meeting in Tor breaks by itself too, and the author would wait minutes for their new packet.
            return forward(&client.net, at, frame).await;
        }
        reply
    };
    let reply = tokio::select! {
        biased;
        // Forbidden while the connection was being made: nothing goes through it any more.
        () = client.until(|| barred(client)) => return (hash, 0),
        reply = road => reply,
    };
    match &key {
        // Whether it arrived is unknown: the letter will still be of use.
        Some(_) if reply.is_err() => {}
        Some(key) => {
            let _ = client.db.write(|t| drop_foreign(t, key));
        }
        // Our internet has just gone: someone else will run the errand.
        None if reply.is_err() && !client.connected() => {}
        None => client.errands.done(&r, reply.as_deref().ok()),
    }
    (hash, reply.map_or(0, |r| r.len() as u64))
}

/// The person has switched it off. Our own network going away is another matter: that may pass.
fn barred(client: &Client) -> bool {
    client.offline().is_ok_and(|on| !on) || client.share().is_ok_and(|s| !s.on)
}

/// The person allowed it, and there is internet of our own.
fn allowed(client: &Client) -> bool {
    client.connected() && client.offline().unwrap_or(false) && client.share().is_ok_and(|s| s.on)
}

/// Records the usage before sending. If it was not recorded or the limit has run out, we do not send.
/// `past` — it is spent already, and only has to be counted.
fn spend(client: &Client, bytes: u64, past: bool) -> bool {
    let write = |t: &mut Tx<'_>| {
        let mut s: Share = t.get(m::SHARE)?.unwrap_or_default();
        if s.day != today() {
            (s.day, s.bytes) = (today(), 0);
        }
        s.bytes += bytes;
        let fits = s.on && s.bytes <= SHARE_DAILY;
        if fits || past {
            t.put(m::SHARE, &s)?;
        }
        Ok::<_, DbError>(fits)
    };
    client.db.write(write).unwrap_or(false)
}

fn drop_foreign(t: &mut Tx<'_>, key: &[u8]) -> std::result::Result<(), DbError> {
    // Two tasks could have taken one record: only the first returns the place.
    let Some(f) = t.get::<Foreign>(key)? else { return Ok(()) };
    let (_, size, _) = place(f.kind);
    let used = t.get::<u64>(size)?.unwrap_or(0);
    t.put(size, &used.saturating_sub(f.data.len() as u64))?;
    let known = m::known(&t.name(&Record { kind: f.kind, data: f.data }.hash())?);
    if let Some(mut k) = t.get::<Known>(&known)? {
        k.seq = None;
        t.put(&known, &k)?;
    }
    t.del(key)
}

/// The copy of our letter that we carry for others. It stays known: a neighbour need not bring it back.
pub(crate) fn drop_copy(t: &mut Tx<'_>, hash: &Hash) -> std::result::Result<(), DbError> {
    let known = t.get::<Known>(&m::known(&t.name(hash)?))?;
    let copy = known.and_then(|k| Some(carried_key(k.kind, k.seq?)));
    copy.map_or(Ok(()), |key| drop_foreign(t, &key))
}

impl Client {
    pub fn offline(&self) -> Result<bool> {
        Ok(self.settings()?.offline)
    }

    /// Turns on exchange with devices nearby. Off by default: the radio is visible to everyone around.
    pub fn set_offline(&self, on: bool) -> Result<()> {
        self.change_settings(|s| {
            s.offline = on;
            Ok(())
        })?;
        self.errands.set_on(on);
        if !on {
            // Nobody will bring an answer now.
            self.errands.online();
            // Next time we are somebody else.
            let mut live = self.live();
            live.name = None;
            live.near.clear();
            drop(live);
            self.count_nearby();
        }
        self.emit(Event::Status);
        self.wake.notify_waiters();
        Ok(())
    }

    pub(crate) fn share(&self) -> Result<Share> {
        Ok(self.db.get(m::SHARE)?.unwrap_or_default())
    }

    /// Lets people nearby send and receive their own through our internet. We do not see the contents or the addressees, but
    /// the traffic is ours, so without consent never.
    pub fn set_share(&self, on: bool) -> Result<()> {
        self.db.write(|t| {
            let s: Share = t.get(m::SHARE)?.unwrap_or_default();
            t.put(m::SHARE, &Share { on, ..s })
        })?;
        self.emit(Event::Status);
        self.wake.notify_waiters();
        Ok(())
    }

    /// Puts receipts for what has come into the queue: all of them or only those that may be named.
    pub(crate) fn receipts(&self, all: bool) -> Result<()> {
        // One confirmation holds 61 numbers, so a contact may come back into the list.
        loop {
            let next = {
                let mut live = self.live();
                live.hush.retain(|_, (_, until)| *until > Instant::now());
                let may = |c: &&u32| all || !live.hush.contains_key(*c);
                let next = live.acks.iter().find(may).copied();
                next.inspect(|contact| _ = live.acks.remove(contact))
            };
            let Some(contact) = next else { return Ok(()) };
            outbox::queue_receipt(self, contact)?;
            // The one who was to send it may have looked when it was neither here nor there.
            self.wake.notify_waiters();
        }
    }

    /// A receipt named right after a letter would tell the neighbour whose that letter is.
    pub(crate) fn hush(&self, contact: u32) -> Result<()> {
        let [some] = random::<1>()?;
        let (now, pause) = (Instant::now(), self.options.pause);
        let mut live = self.live();
        // What comes now has a deadline of its own, unless letters come so often that receipts would never be named.
        let cut = |latest: Instant, until| until == latest && latest + pause * 8 > now;
        live.hush.retain(|_, (latest, until)| *until > now || cut(*latest, *until));
        let (latest, until) = live.hush.entry(contact).or_insert((now + pause * 8, now));
        *until = (now + pause * (1 + u32::from(some % 4))).max(*until).min(*latest);
        Ok(())
    }

    /// So long nobody nearby may learn that something has come from them.
    pub(crate) fn hushed(live: &Live, contact: u32) -> Option<Duration> {
        let (_, until) = live.hush.get(&contact)?;
        Some(until.saturating_duration_since(Instant::now())).filter(|left| !left.is_zero())
    }

    /// All that is worth giving to a neighbour: our own not confirmed yet and other people's to carry. If we `began` to
    /// talk to one, only the receipts made before that, and not those that may not be named yet.
    fn records(
        &self,
        most: usize,
        began: Option<u64>,
        known: &[(Vec<u8>, Known)],
    ) -> Result<Vec<Offer>> {
        outbox::expire(self)?;
        let quiet: HashSet<u32> = {
            let live = self.live();
            live.hush
                .iter()
                .filter(|(_, (_, until))| *until > Instant::now())
                .map(|(c, _)| *c)
                .collect()
        };
        let may = |i: &Outgoing| {
            began
                .is_none_or(|began| !i.once || i.created_ms <= began && !quiet.contains(&i.contact))
        };
        let now = now_ms();
        // «I have seen it» waits on purpose, and nobody may learn the moment from those nearby either.
        let early = |i: &Outgoing| {
            i.tries == 0 && i.next_ms > now && outbox::kind(i) == Some(crate::content::WATCHED)
        };
        let (mut out, mut files) = (Bundle::default(), Vec::new());
        let mut items = self.db.scan::<Outgoing>(&m::outbox())?;
        // Confirmations and new addresses go first: they free the neighbor's queue, and otherwise two full sets of attachments
        // would wait for each other.
        items.sort_by_key(|(_, item)| !outbox::urgent(item));
        let mut items: Vec<_> = items.into_iter().filter(|(_, i)| may(i) && !early(i)).collect();
        // Those that do not fit get their turn next time: a letter to whoever stands beside us must not wait for ever behind
        // a heap for somebody who is away.
        let urgent = items.partition_point(|(_, item)| outbox::urgent(item));
        // Each may go twice: as it is, and as a request to somebody with internet.
        let many = items.len() > MAX_RECORDS / 4;
        if let Some(rest) = items.get_mut(urgent..).filter(|rest| many && !rest.is_empty()) {
            rest.rotate_left(u32::from_be_bytes(random()?) as usize % rest.len());
        }
        for (key, _) in items {
            let seq = m::seq_of(&key);
            let sealed = self.db.write(|t| {
                // The record is read again: it may already have been confirmed or removed.
                let keep = |i: &Outgoing| {
                    let keep = RESEAL_MS.max(i.sealed_ms.saturating_sub(i.created_ms));
                    // The request inside grows old, and then nobody can deliver it.
                    if i.relay.is_some() { keep.min(RELAY_MS) } else { keep }
                };
                // Or made by a clock that was ahead: nobody takes a request from the future.
                let old =
                    |i: &Outgoing| i.sealed_ms + keep(i) < now || i.sealed_ms > now + RESEAL_MS;
                if let Some(mut item) = t.get::<Outgoing>(&key)?
                    && item.envelope.is_some()
                    && old(&item)
                {
                    (item.envelope, item.relay) = (None, None);
                    t.put(&key, &item)?;
                }
                outbox::seal(t, seq)
            });
            let (item, to) = match sealed {
                Ok(Some(ready)) => ready,
                // Without it the file or the neighbour would lack a letter, and nobody would know.
                Err(ClientError::Db(e)) => return Err(e.into()),
                // The other side has not confirmed the handshake yet: it is not time for this record.
                _ => continue,
            };
            let relay = match &item.relay {
                None => self.relay_packet(&key, &to, &item)?,
                ready => ready.clone(),
            };
            let envelope = item.envelope.unwrap_or_default();
            if let Some(data) = relay {
                out.own(seq, 2, data);
            }
            out.own(seq, 1, envelope);
            if let Some(upload) = item.upload
                && let Some(u) = self.db.get::<Upload>(&m::upload(upload))?
                && u.size as usize <= most
            {
                match self.chunk_hashes(upload, &u) {
                    Ok(hashes) => files.push((hashes, Arc::new(u))),
                    Err(ClientError::Db(e)) => return Err(e.into()),
                    // One file that is no longer here must not hold up the others.
                    Err(_) => {}
                }
            }
        }
        // There may be more of them than fit: each time we begin with another one.
        let from = u32::from_be_bytes(random()?) as usize % files.len().max(1);
        files.rotate_left(from);
        for (hashes, u) in files {
            for (i, hash) in (0..).zip(hashes.iter()) {
                out.push(3, *hash, Source::Chunk(u.clone(), i));
            }
        }
        let mut carried: Vec<_> =
            known.iter().filter_map(|(_, k)| Some((k.seq?, k.kind, k.hash))).collect();
        carried.sort_unstable();
        // Not everything fits into one visit, and a neighbour may have a part of it: each time we begin
        // with another one.
        let from = u32::from_be_bytes(random()?) as usize % carried.len().max(1);
        carried.rotate_left(from);
        let ready: HashSet<Hash> = out.letters.iter().map(|o| o.hash).collect();
        for (seq, kind, hash) in carried.into_iter().filter(|(.., hash)| !ready.contains(hash)) {
            out.push(kind, hash, Source::Carried(seq));
        }
        out.letters.append(&mut out.parts);
        Ok(out.letters)
    }

    /// Chunks are encrypted the same way every time: it is enough to do it once.
    fn chunk_hashes(&self, upload: u64, u: &Upload) -> Result<Arc<[Hash]>> {
        if let Some(ready) = self.live().chunks.get(&upload) {
            return Ok(ready.clone());
        }
        let all = (0..attachments::count(u.size)).map(|i| {
            let data = attachments::chunk(self, u, i)?;
            Ok(short_hash(&[&[3], &data]))
        });
        let all: Arc<[Hash]> = all.collect::<Result<Vec<_>>>()?.into();
        self.live().chunks.insert(upload, all.clone());
        Ok(all)
    }

    /// `None` — it is no longer here.
    fn fetch(&self, offer: Offer) -> Result<Option<Record>> {
        let kind = offer.kind;
        let mut own = None;
        let data = match offer.from {
            Source::Ready(data) => Some(data),
            Source::Own(seq, data) => {
                own = Some(seq);
                Some(data)
            }
            // The message may have been deleted while we were talking.
            Source::Chunk(u, i) => match attachments::chunk(self, &u, i) {
                Err(ClientError::Db(e)) => return Err(e.into()),
                piece => piece.ok(),
            },
            Source::Carried(seq) => {
                self.db.get::<Foreign>(&carried_key(kind, seq))?.map(|f| f.data)
            }
        };
        let Some(data) = data else { return Ok(None) };
        let r = Record { kind, data };
        if errand::size(kind).is_some() {
            return Ok(Some(r));
        }
        let key = m::known(&self.db.name(&offer.hash)?);
        if own.is_none() && self.db.get::<Known>(&key)?.is_some() {
            return Ok(Some(r));
        }
        self.db.write(|t| {
            if let Some(seq) = own {
                // Taken back meanwhile.
                let Some(mut item) = t.get::<Outgoing>(&m::out_item(seq))? else { return Ok(None) };
                // Together with the copy: one that the letter does not know of could not be taken back.
                // Carried, a receipt would be named to the next neighbour at once, see `hush`.
                if item.once && Self::hushed(&self.live(), item.contact).is_some() {
                    return Ok(Some(r));
                }
                if !item.copies.contains(&offer.hash) {
                    item.copies.push(offer.hash);
                    t.put(&m::out_item(seq), &item)?;
                }
            }
            self.remember(t, &r)?;
            Ok(Some(r))
        })
    }

    /// The author goes on carrying a letter, like anybody who has taken it: otherwise the neighbour
    /// would bring it back, and what the author lacks would tell whose letter it is.
    fn remember(&self, t: &mut Tx<'_>, r: &Record) -> Result<()> {
        if r.kind != 3 {
            return self.carry(t, r.clone(), true).map(drop);
        }
        let hash = r.hash();
        let key = m::known(&t.name(&hash)?);
        // shortcut: pieces of our attachments are only named, not kept twice; keep them too if
        // a neighbour comparing lists turns out to be a real danger.
        let seen = Known { hash, kind: r.kind, seq: None, own: true, time_ms: now_ms() };
        Ok(t.put(&key, &seen)?)
    }

    /// A private request with this envelope: a neighbor who has internet will send it.
    fn relay_packet(&self, key: &[u8], to: &Queue, item: &Outgoing) -> Result<Option<Vec<u8>>> {
        self.db.write(|t| {
            // Not from the book: it may be a moment behind, and without a request nobody can send the letter on. In one go
            // with the rest: kept after they have named another address, it would lead to nobody.
            let contact = t.get::<Contact>(&m::contact(item.contact))?;
            let packet = contact.and_then(|c| wrap(&c.place, to, item));
            let (Some(envelope), Some(packet)) = (&item.envelope, packet) else { return Ok(None) };
            let now = t.get::<Outgoing>(key)?;
            let Some(mut now) = now.filter(|i| i.envelope.as_ref() == Some(envelope)) else {
                return Ok(Some(packet));
            };
            // An exchange with another neighbor could have assembled the packet before us.
            if now.relay.is_none() {
                now.relay = Some(packet);
                t.put(key, &now)?;
            }
            Ok(now.relay)
        })
    }

    /// How many bytes of other people's letters may be taken now.
    fn room(&self) -> usize {
        Self::refill(&mut self.live())
    }

    fn refill(live: &mut Live) -> usize {
        let (left, since) = live.room.unwrap_or((LETTERS, Instant::now()));
        let more = LETTERS as f64 * since.elapsed().as_secs_f64() / 60.0;
        let left = left.saturating_add(more as usize).min(LETTERS);
        live.room = Some((left, Instant::now()));
        left
    }

    /// Takes a place for a letter, at once for all who talk to us now.
    fn take_room(&self, size: usize) -> bool {
        let mut live = self.live();
        let left = Self::refill(&mut live).checked_sub(size);
        live.room = left.map(|left| (left, Instant::now())).or(live.room);
        left.is_some()
    }

    /// Accepts records. Our own are parsed, others' are taken to carry.
    /// `near` — brought by a neighbour, whom nobody has chosen; `room` is what they may still bring for others.
    pub(crate) fn accept(
        &self,
        records: Vec<Record>,
        near: bool,
        room: &mut errand::Room,
    ) -> Result<Summary> {
        let (errands, records): (Vec<_>, Vec<_>) =
            records.into_iter().partition(|r| errand::size(r.kind).is_some());
        let (own, carried) = self.errands.accept(errands, room);
        // Between the look whose a piece is and its place among the foreign ones, nobody else may bring the letter that
        // makes it ours.
        let _taking = self.taking.lock().unwrap_or_else(PoisonError::into_inner);
        let mut sum = Summary { own, carried, given: 0 };
        let (mut fresh, mut once) = (Vec::new(), HashSet::new());
        for r in records {
            if near && r.kind != 3 {
                // We named how much we take, and looking whose it is costs more than sending it.
                room.letters = room.letters.saturating_add(r.data.len());
                if room.letters > LETTERS {
                    continue;
                }
            }
            let hash = r.hash();
            if once.insert(hash) && !self.db.has(&m::known(&self.db.name(&hash)?))? {
                fresh.push(r);
            }
        }
        // Envelopes before chunks: from them we learn the attachment keys.
        fresh.sort_by_key(|r| r.kind);
        // A handshake step opens a new queue, and a record put aside may turn out to be ours.
        loop {
            let before = fresh.len();
            let mut left = Vec::new();
            for r in fresh {
                // Anyone who knows our address can write it on a request for somebody's internet: garbage has to go
                // the way of other people's. The letter itself comes beside it.
                if !(near && r.kind == 2) && self.take_own(r.kind, &r.data)? {
                    sum.own += 1;
                    // It goes on like all the others, and like them only while there is room: a contact could push
                    // out all we carry.
                    if !near || r.kind == 3 || self.take_room(r.data.len()) {
                        self.db.write(|t| self.carry(t, r, true))?;
                    }
                } else {
                    left.push(r);
                }
            }
            fresh = left;
            if fresh.len() == before || fresh.is_empty() {
                break;
            }
        }
        fresh.retain(|r| !near || r.kind == 3 || self.take_room(r.data.len()));
        // Many at once: each transaction waits for the disk, and the neighbour waits for us.
        for some in fresh.chunks(64) {
            sum.carried += self.db.write(|t| {
                some.iter().try_fold(0, |n, r| {
                    Ok::<_, ClientError>(n + usize::from(self.carry(t, r.clone(), false)?))
                })
            })?;
        }
        if sum.own + sum.carried > 0 {
            self.wake.notify_waiters();
        }
        sum.own += self.recheck_taken()?;
        Ok(sum)
    }

    /// Parses a record if it is for us.
    fn take_own(&self, kind: u8, data: &[u8]) -> Result<bool> {
        match kind {
            1 => match inbox::owner(self, data)? {
                Some(contact) => {
                    self.met(contact)?;
                    self.hush(contact)?;
                    Ok(inbox::receive(self, contact, data)? != inbox::Found::Alien)
                }
                None => Ok(false),
            },
            // A request to our own service. The envelope itself has come from the neighbour as well.
            2 => Ok(self.book()?.own.iter().any(|(_, at)| data.starts_with(at))),
            3 => attachments::match_chunk(self, data),
            _ => Ok(false),
        }
    }

    /// The contact was in touch without the internet.
    fn met(&self, contact: u32) -> Result<()> {
        self.db.write(|t| {
            if let Some(mut c) = Contact::load(t, contact)?
                && c.near_day != today()
            {
                c.near_day = today();
                c.save(t)?;
            }
            Ok::<_, ClientError>(())
        })
    }

    /// `false` if we had it already.
    fn carry(&self, t: &mut Tx<'_>, r: Record, own: bool) -> Result<bool> {
        let (hash, size) = (r.hash(), r.data.len() as u64);
        let (part, counter, most) = place(r.kind);
        let all = m::foreign_part(part);
        // Two neighbours may bring the same at the same moment.
        let known = m::known(&t.name(&hash)?);
        if t.has(&known)? {
            return Ok(false);
        }
        let (kind, seq, time_ms) = (r.kind, t.next(m::COUNTER)?, now_ms());
        let mut used = t.get::<u64>(counter)?.unwrap_or(0);
        while used + size > most
            && let Some(oldest) = t.first(&all, &all)?
        {
            // Any one leaves, not the oldest: then a stream of garbage does not take everything.
            let from = m::seq_of(&oldest);
            let any = from + u64::from_be_bytes(random()?) % (seq - from).max(1);
            let any = t.first(&all, &m::foreign(part, any))?.unwrap_or(oldest);
            drop_foreign(t, &any)?;
            used = t.get::<u64>(counter)?.unwrap_or(0);
        }
        t.put(&m::foreign(part, seq), &Foreign { kind, data: r.data, time_ms })?;
        t.put(&known, &Known { hash, kind, seq: Some(seq), own, time_ms })?;
        t.put(counter, &(used + size))?;
        self.live().newest = seq;
        Ok(true)
    }

    /// A record taken earlier as another's may have become ours: a queue or an upload appeared.
    pub(crate) fn recheck_carried(&self) -> Result<usize> {
        // What is being taken right now would be put among the foreign ones after our look.
        let _taking = self.taking.lock().unwrap_or_else(PoisonError::into_inner);
        self.recheck_taken()
    }

    fn recheck_taken(&self) -> Result<usize> {
        let mut own = 0;
        // A record that was found opens a new queue or upload itself: then one more pass is needed.
        while std::mem::take(&mut self.live().recheck) {
            // Not finished: the next one has to begin again.
            own += self.recheck_once().inspect_err(|_| self.live().recheck = true)?;
        }
        Ok(own)
    }

    fn recheck_once(&self) -> Result<usize> {
        // We are asked while the change is still being written, and until that is over we would look at what was before.
        self.db.write::<_, DbError>(|_| Ok(()))?;
        let mut own = 0;
        // In the order they came: a handshake opens what was written after it.
        let mut all = self.db.scan::<Known>(&m::known_all())?;
        all.sort_unstable_by_key(|(_, k)| k.seq);
        for (key, k) in all {
            let Some(seq) = k.seq.filter(|_| !k.own) else { continue };
            let carried = carried_key(k.kind, seq);
            let Some(f) = self.db.get::<Foreign>(&carried)? else { continue };
            if self.take_own(f.kind, &f.data)? {
                own += 1;
                self.db.write::<_, DbError>(|t| {
                    let Some(k) = t.get::<Known>(&key)? else { return Ok(()) };
                    t.put(&key, &Known { own: true, ..k })
                })?;
            }
        }
        Ok(own)
    }

    /// A bundle to be carried as a file.
    pub fn export_bundle(&self) -> Result<Vec<u8>> {
        self.receipts(true)?;
        let (mut out, mut count) = (Vec::new(), 0_u32);
        for offer in self.records(SMALL, None, &self.db.scan(&m::known_all())?)? {
            // The whole file, with the head: a phone does not open a bigger one.
            let size = FILE_MAGIC.len() + 4 + out.len() + 1 + Record::size(offer.kind).unwrap_or(0);
            if size as u64 > MAX_FOREIGN {
                break;
            }
            let Some(r) = self.fetch(offer)? else { continue };
            out.push(r.kind);
            out.extend_from_slice(&r.data);
            count += 1;
        }
        Ok([&FILE_MAGIC[..], &count.to_be_bytes(), &out].concat())
    }

    /// Writes the bundle next to the target and only then gives it its name: running out of space will not spoil the previous
    /// one.
    pub fn export_file(&self, path: &Path) -> Result<()> {
        self.write_out(path, |mut file| {
            file.write_all(&self.export_bundle()?).map_err(|e| DbError::from(e).into())
        })
    }

    pub fn import_bundle(&self, raw: &[u8]) -> Result<Summary> {
        // The person has chosen this file: all of it is taken.
        self.accept(parse_bundle(raw)?, false, &mut errand::Room::default())
    }

    pub fn import_file(&self, path: &Path) -> Result<Summary> {
        self.import_bundle(&read_most(path, 2 * MAX_FOREIGN as usize)?)
    }

    /// The exchange over any two-way stream: TCP in the local network or Bluetooth. One connection
    /// for the whole conversation: an answer to a handshake is born only after the letter has been
    /// taken, and over Bluetooth it is connecting that fails most often.
    pub async fn sync<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        stream: S,
        via: Near,
        initiator: bool,
    ) -> Result<Summary> {
        self.sync_over(stream, via, None, initiator).await
    }

    /// `line` is the network interface it goes over, see `talks`.
    pub(crate) async fn sync_over<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        stream: S,
        via: Near,
        line: Option<String>,
        initiator: bool,
    ) -> Result<Summary> {
        // Before the greeting: a slow one may last until the name changes.
        let (own, met) = (self.nearby_name()?, Some(tokio::time::Instant::now()));
        let (mut rd, mut wr) = split(stream);
        let (send, recv, sum) = timed(greet(&mut rd, &mut wr, initiator)).await?;
        let mut tx = Sealed { io: wr, key: send, n: 0 };
        let mut rx = Sealed { io: rd, key: recv, n: 0 };
        let mut talk = Talk {
            via,
            line,
            own,
            sum,
            met,
            left: via.most(),
            letters: LETTERS,
            ..Talk::default()
        };
        for round in 0..MAX_ROUNDS {
            match self.round(&mut tx, &mut rx, &mut talk).await {
                Ok(true) => {}
                Ok(false) => break,
                // What has been taken before the break stays taken.
                Err(e) if matches!(e, ClientError::Db(_)) => return Err(e),
                Err(e) if round == 0 && talk.taken.own + talk.taken.carried == 0 => return Err(e),
                Err(_) => return Ok(Summary { given: talk.arrived, ..talk.taken }),
            }
        }
        // "I have everything", both ways: a closed Bluetooth channel drops what the other side has
        // not read yet. No answer means that they have already got theirs and left.
        let (_, bye) = tokio::join!(tx.send_all(&[]), rx.recv_all(0));
        if bye.is_ok() {
            talk.arrived += talk.given;
            self.errands.gave(talk.offered);
            self.talked(via, talk.peer, talk.told);
        }
        let _ = timed(async { Ok(tx.io.shutdown().await?) }).await;
        Ok(Summary { given: talk.arrived, ..talk.taken })
    }

    /// Lists of what each has, then what the other lacks. `false` — neither lacked anything, and both
    /// see it.
    async fn round<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
        &self,
        tx: &mut Sealed<W>,
        rx: &mut Sealed<R>,
        talk: &mut Talk,
    ) -> Result<bool> {
        let newest = self.live().newest;
        // A receipt named right after a letter would tell the neighbour whose that letter is. Not in the same
        // conversation either, however long it is.
        if talk.mine.is_none() {
            self.receipts(false)?;
            (talk.began, talk.since) = (now_ms(), Some(Instant::now()));
        }
        let mut known = self.db.scan::<Known>(&m::known_all())?;
        let mine = self.records(talk.via.attachment(), Some(talk.began), &known)?;
        let mut have = self.errands.seen(talk.since);
        have.extend(mine.iter().map(|o| o.hash));
        if known.len() > MAX_KNOWN + MAX_KNOWN / 4 {
            forget_old(&self.db)?;
        }
        // If not all fit, the neighbour is more likely to offer again what has come lately.
        known.sort_by_key(|(_, k)| std::cmp::Reverse(k.time_ms));
        have.extend(known.iter().map(|(_, k)| k.hash));
        // The whole list goes once, later rounds add to it. Twice in the list would spoil the sum.
        let mut once = HashSet::new();
        have.retain(|hash| !talk.listed.contains(hash) && once.insert(*hash));
        // The first line is our name: only so does the one who was called learn who has come.
        // Then how many bytes of letters we can take, but never nothing: some may be for us.
        let room = self.room().max(LEAST) as u32;
        let mut lines = [&talk.own[..], &room.to_be_bytes(), &[0; 4]].concat();
        let first = talk.mine.is_none();
        let own = talk.mine.get_or_insert_with(|| sums(&talk.sum, &have));
        if first {
            lines.extend(own.as_flattened());
        } else {
            have.truncate(talk.via.list());
            lines.extend(have.as_flattened());
        }
        // We write and read at the same time: otherwise two full queues would block each other.
        let (sent, theirs) = tokio::join!(tx.send_all(&lines), rx.recv_all(MAX_RECORDS * 16));
        let theirs = theirs?;
        let (name, theirs) = theirs.split_at_checked(16).ok_or(ClientError::BadInput)?;
        let (peer, room) = name.split_first_chunk().ok_or(ClientError::BadInput)?;
        let room = u32::from_be_bytes(*room.first_chunk().ok_or(ClientError::BadInput)?);
        // Somebody else's name would count our letters as given to them.
        if *peer == talk.own || !first && *peer != talk.peer {
            return Err(ClientError::BadInput);
        }
        talk.peer = *peer;
        talk.letters = talk.letters.min(room as usize);
        let theirs = if first {
            sent.as_ref().map_err(|_| ClientError::NoNetwork)?;
            let sums: &Sums =
                theirs.as_chunks::<8>().0.try_into().map_err(|_| ClientError::BadInput)?;
            let same = |hash: &Hash| sums.get(shelf(hash)) == own.get(shelf(hash));
            let (both, rest): (Vec<_>, Vec<_>) = have.into_iter().partition(same);
            talk.theirs.extend(&both);
            talk.listed.extend(both);
            have = rest;
            have.truncate(talk.via.list());
            let (sent, theirs) =
                tokio::join!(tx.send_all(have.as_flattened()), rx.recv_all(MAX_RECORDS * 16));
            sent?;
            theirs?
        } else {
            theirs.to_vec()
        };
        let (theirs, []) = theirs.as_chunks::<16>() else { return Err(ClientError::BadInput) };
        if talk.theirs.len() + theirs.len() > MAX_ROUNDS * MAX_RECORDS {
            return Err(ClientError::TooLarge);
        }
        talk.theirs.extend(theirs);
        talk.listed.extend(have);
        // A new list means that what we gave before it has arrived.
        self.talked(talk.via, talk.peer, talk.told.take());
        talk.arrived += std::mem::take(&mut talk.given);
        // They have confirmed that and left.
        sent?;
        // In every round: a long conversation is not silence.
        if let Some(line) = &talk.line {
            self.count_talk(line);
        }
        self.errands.gave(talk.offered.drain(..).filter(|hash| talk.theirs.contains(hash)));

        // Letters are small and come first, pieces of attachments last.
        let lacks = mine.into_iter().filter(|o| !talk.theirs.contains(&o.hash));
        let (parts, letters): (Vec<_>, Vec<_>) = lacks.partition(|o| o.kind == 3);
        let errands = self.errands.offer(&talk.theirs, &mut talk.may, talk.since);
        let errands = errands.into_iter().map(|r| Offer {
            kind: r.kind,
            hash: r.hash(),
            from: Source::Ready(r.data),
        });
        let (mut out, mut all) = (Vec::new(), true);
        for offer in letters.into_iter().chain(errands).chain(parts) {
            let size = 1 + Record::size(offer.kind).unwrap_or(0);
            let letter = matches!(offer.kind, 1 | 2);
            if size > talk.left || letter && size > talk.letters {
                all = false;
                continue;
            }
            let (hash, errand) = (offer.hash, errand::size(offer.kind).is_some());
            let Some(r) = self.fetch(offer)? else { continue };
            talk.offered.extend(errand.then_some(hash));
            talk.letters -= if letter { size } else { 0 };
            talk.left -= size;
            out.push(r.kind);
            out.extend_from_slice(&r.data);
            talk.given += 1;
        }
        // Not all fitted: come again soon.
        talk.told = Some(if all { newest } else { 0 });
        let mut got = Vec::new();
        let most = talk.via.most();
        let time =
            talk.via.lasts().saturating_sub(talk.met.map_or(Duration::ZERO, |met| met.elapsed()));
        let both = async { tokio::join!(tx.send_all(&out), rx.recv_into(&mut got, most)) };
        let over = (Err(ClientError::NoNetwork), Err(ClientError::NoNetwork));
        let (sent, heard) = tokio::time::timeout(time, both).await.unwrap_or(over);
        if heard.is_err() {
            // They have walked away in the middle, or are too slow. Each record is whole by itself, and the radio has worked for them.
            got.truncate(whole(&got));
        }
        let got = parse_records(&got)?;
        let more = talk.given > 0 || !got.is_empty();
        if more {
            let sum = self.accept(got, true, &mut talk.errands)?;
            talk.taken.own += sum.own;
            talk.taken.carried += sum.carried;
        }
        sent.and(heard).map(|()| more)
    }
}

/// A neighbour who says whatever is in `data`: lists with a length of two bytes before each. For `fuzz/`.
#[cfg(fuzzing)]
#[allow(clippy::unwrap_used)]
pub fn overhear(client: &Client, mut data: &[u8]) {
    let key = || Key::new([1; 32]);
    let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build();
    runtime.unwrap().block_on(async {
        let mut said = Vec::new();
        let mut theirs = Sealed { io: &mut said, key: key(), n: 0 };
        while let Some((size, rest)) = data.split_first_chunk() {
            let (list, rest) =
                rest.split_at(usize::from(u16::from_be_bytes(*size)).min(rest.len()));
            let mut list = list.to_vec();
            // The first one has one right size, and nothing else would get past it.
            if theirs.n == 0 {
                list.resize(16 + size_of::<Sums>(), 0);
            }
            theirs.send_all(&list).await.unwrap();
            data = rest;
        }
        let mut tx = Sealed { io: tokio::io::sink(), key: key(), n: 0 };
        let mut rx = Sealed { io: &said[..], key: key(), n: 0 };
        let mut talk = Talk { left: Near::Lan.most(), letters: LETTERS, ..Talk::default() };
        while let Ok(true) = client.round(&mut tx, &mut rx, &mut talk).await {}
    });
}

/// One conversation with a neighbour.
#[derive(Default)]
struct Talk {
    via: Near,
    line: Option<String>,
    /// Our name in this conversation: a new one in the middle would tell that both are us.
    own: PeerId,
    peer: PeerId,
    /// So many bytes may still be given: in all, and of letters.
    left: usize,
    letters: usize,
    /// What they may still bring for others, in all rounds together, and what we may.
    errands: errand::Room,
    may: errand::Room,
    began: u64,
    /// The same by the clock that only goes forward.
    since: Option<Instant>,
    /// When they met, before the greeting: whoever called `sync` counts from there.
    met: Option<tokio::time::Instant>,
    /// The key of the sums, and those of our list, sent in the first round.
    sum: Key,
    mine: Option<Sums>,
    theirs: HashSet<Hash>,
    /// What they already know that we have.
    listed: HashSet<Hash>,
    /// Errands given in the last round, our newest letter then and the number of records: nothing counts until they
    /// confirm.
    offered: Vec<Hash>,
    told: Option<u64>,
    given: usize,
    /// So many records have certainly come to them.
    arrived: usize,
    /// What we have got.
    taken: Summary,
}

/// First into the other side's mailbox: there it is sure to be accepted, while they themselves may be offline.
fn wrap(place: &Place, queue: &Queue, item: &Outgoing) -> Option<Vec<u8>> {
    let to = match (&place.mailbox, place.service) {
        (Some(mailbox), _) => To::mailbox(item.contact, mailbox),
        (None, Some(at)) => To::person(item.contact, at, queue),
        _ => return None,
    };
    let to = to.ok()?;
    let envelope = item.envelope.clone()?;
    let request = Request::Put { ticket: *to.ticket, tok: queue.token(&to.at).ok()?, envelope };
    Some(errand::pack(&to, &request).ok()?.0.data)
}

/// Parsing a bundle file. The data is foreign: the size of every record is known in advance.
pub fn parse_bundle(raw: &[u8]) -> crate::Result<Vec<Record>> {
    let mut r = Reader::new(raw);
    if r.take(6)? != FILE_MAGIC {
        return Err(crate::Error::Format);
    }
    let count = r.u32()? as usize;
    let records = parse_records(r.rest())?;
    if records.len() == count { Ok(records) } else { Err(crate::Error::Format) }
}

pub fn parse_records(raw: &[u8]) -> crate::Result<Vec<Record>> {
    let mut out = Vec::new();
    let mut left = raw.len();
    let mut r = Reader::new(raw);
    while left > 0 {
        if out.len() >= MAX_RECORDS {
            return Err(crate::Error::Limit);
        }
        let record = Record::read(&mut r)?;
        left -= 1 + record.data.len();
        out.push(record);
    }
    Ok(out)
}

/// How many bytes at the beginning are whole records.
fn whole(raw: &[u8]) -> usize {
    let mut end = 0;
    while let Some(size) = raw.get(end).and_then(|kind| Record::size(*kind))
        && raw.len() - end > size
    {
        end += 1 + size;
    }
    end
}

/// A communication error with a neighbor: it can be retried at any moment.
struct Broken;

impl From<std::io::Error> for Broken {
    fn from(_: std::io::Error) -> Self {
        Self
    }
}

impl From<crate::Error> for Broken {
    fn from(_: crate::Error) -> Self {
        Self
    }
}

async fn timed<T>(f: impl Future<Output = std::result::Result<T, Broken>>) -> Result<T> {
    tokio::time::timeout(IDLE, f)
        .await
        .ok()
        .and_then(std::result::Result::ok)
        .ok_or(ClientError::NoNetwork)
}

/// A one-time key per session. It does not identify the neighbor: it only protects against listening nearby.
async fn greet<R, W>(
    rd: &mut R,
    wr: &mut W,
    initiator: bool,
) -> std::result::Result<(Key, Key, Key), Broken>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    const INFO: &[u8] = b"msgr/v1/sync";
    wr.write_all(STREAM_MAGIC).await?;
    let mut magic = [0; 6];
    wr.flush().await?;
    rd.read_exact(&mut magic).await?;
    if &magic != STREAM_MAGIC {
        return Err(Broken);
    }
    let exporter = if initiator {
        let sk = hpke::Secret::generate()?;
        wr.write_all(&sk.public()).await?;
        wr.flush().await?;
        let mut sealed = vec![0; hpke::ENC + 16];
        rd.read_exact(&mut sealed).await?;
        hpke::open(&sk, INFO, &[], &sealed)?.1
    } else {
        let mut pk = vec![0; hpke::PK];
        rd.read_exact(&mut pk).await?;
        let (sealed, exporter) = hpke::seal(&pk, INFO, &[], Vec::new())?;
        wr.write_all(&sealed).await?;
        wr.flush().await?;
        exporter
    };
    let (a2b, b2a) = (exporter.export(b"a2b")?, exporter.export(b"b2a")?);
    let sum = exporter.export(b"sum")?;
    Ok(if initiator { (a2b, b2a, sum) } else { (b2a, a2b, sum) })
}

/// A stream of encrypted frames: `length[4] | AEAD`, the frame number in the nonce. An empty frame is the end of the list.
struct Sealed<T> {
    io: T,
    key: Key,
    n: u64,
}

impl<T> Sealed<T> {
    fn nonce(&mut self) -> [u8; 12] {
        let mut nonce = [0; 12];
        for (o, b) in nonce.iter_mut().skip(4).zip(self.n.to_be_bytes()) {
            *o = b;
        }
        self.n += 1;
        nonce
    }
}

impl<W: AsyncWrite + Unpin> Sealed<W> {
    async fn send_all(&mut self, data: &[u8]) -> Result<()> {
        for chunk in data.chunks(FRAME).chain(std::iter::once(&[][..])) {
            let nonce = self.nonce();
            timed(async {
                let frame = seal(&self.key, nonce, &[], chunk.to_vec())?;
                self.io.write_all(&(frame.len() as u32).to_be_bytes()).await?;
                self.io.write_all(&frame).await?;
                Ok(self.io.flush().await?)
            })
            .await?;
        }
        Ok(())
    }
}

impl<R: AsyncRead + Unpin> Sealed<R> {
    async fn recv_all(&mut self, max: usize) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        self.recv_into(&mut out, max).await.map(|()| out)
    }

    /// Into the empty `out`, where what has come before a break stays.
    async fn recv_into(&mut self, out: &mut Vec<u8>, max: usize) -> Result<()> {
        loop {
            let nonce = self.nonce();
            let chunk = timed(async {
                let len = self.io.read_u32().await? as usize;
                if len > FRAME + 16 {
                    return Err(Broken);
                }
                let mut frame = vec![0; len];
                self.io.read_exact(&mut frame).await?;
                Ok(open(&self.key, nonce, &[], &frame)?)
            })
            .await?;
            if chunk.is_empty() {
                return Ok(());
            }
            if out.len() + chunk.len() > max {
                out.clear();
                return Err(ClientError::TooLarge);
            }
            out.extend_from_slice(&chunk);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::testkit::{outbox, setup, texts};

    /// Without permission and beyond the daily limit others' data does not leave, tomorrow the count starts anew.
    #[test]
    fn sharing_never_exceeds_consent() {
        let (_dir, a, _) = setup("share");
        assert!(!a.share().unwrap().on && !spend(&a, 1, false), "forbidden by default");
        a.set_share(true).unwrap();
        assert!(spend(&a, SHARE_DAILY - 1, false) && spend(&a, 1, false));
        assert!(!spend(&a, 1, false));
        assert_eq!(a.share().unwrap().bytes, SHARE_DAILY, "a refusal adds no usage");
        a.set_share(false).unwrap();
        a.set_share(true).unwrap();
        assert!(!spend(&a, 1, false), "the switch does not reset the count");
        let yesterday = Share { on: true, day: today() - 1, bytes: SHARE_DAILY };
        a.db.write::<_, DbError>(|t| t.put(m::SHARE, &yesterday)).unwrap();
        assert!(spend(&a, 1, false));
        assert_eq!(a.share().unwrap().bytes, 1);
        // What has already come counts even past the limit, and closes it.
        spend(&a, SHARE_DAILY, true);
        assert!(a.share().unwrap().bytes > SHARE_DAILY && !spend(&a, 1, false));
    }

    fn carry(a: &Client, r: Record, own: bool) {
        a.db.write(|t| a.carry(t, r, own)).unwrap();
    }

    /// What the counters say is what is there, and every remembered letter that is still here can be given.
    fn whole(a: &Client) -> Vec<Hash> {
        let there = a.db.scan::<Foreign>(&m::foreign_all()).unwrap();
        for kind in [1, 3] {
            let (_, counter, most) = place(kind);
            let same = there.iter().filter(|(_, f)| place(f.kind) == place(kind));
            let size = same.map(|(_, f)| f.data.len() as u64).sum::<u64>();
            assert_eq!(a.db.get::<u64>(counter).unwrap().unwrap_or(0), size);
            assert!(size <= most);
        }
        let offers = a.records(SMALL, None, &a.db.scan(&m::known_all()).unwrap()).unwrap();
        assert_eq!(offers.len(), there.len());
        let checked = offers.into_iter().map(|o| {
            let hash = o.hash;
            assert_eq!(a.fetch(o).unwrap().unwrap().hash(), hash);
            hash
        });
        checked.collect()
    }

    pub fn garbage(kind: u8, i: u16) -> Record {
        let size = Record::size(kind).unwrap();
        Record { kind, data: i.to_be_bytes().repeat(size / 2 + 1)[..size].to_vec() }
    }

    fn known(a: &Client, hash: &Hash) -> Option<Known> {
        a.db.get(&m::known(&a.db.name(hash).unwrap())).unwrap()
    }

    /// What was noted while our clock was ahead does not stay until that time comes.
    #[test]
    fn a_clock_put_right_frees_what_it_noted() {
        let (_dir, a, b) = crate::testkit::friends("clock-ahead");
        let far = now_ms() + 30 * RELAY_MS;
        let r = garbage(1, 7);
        let hash = r.hash();
        carry(&a, r, false);
        a.db.write::<_, DbError>(|t| {
            for (key, mut k) in t.scan::<Known>(&m::known_all())? {
                k.time_ms = far;
                t.put(&key, &k)?;
            }
            Ok(())
        })
        .unwrap();
        forget_old(&a.db).unwrap();
        assert!(known(&a, &hash).unwrap().time_ms <= now_ms());
        a.send_text(1, "из будущего").unwrap();
        a.export_bundle().unwrap();
        a.db.write::<_, DbError>(|t| {
            for (key, item) in t.scan::<Outgoing>(&m::outbox())? {
                t.put(
                    &key,
                    &Outgoing {
                        sealed_ms: far,
                        relay: item.relay.as_ref().map(|_| vec![7; 9]),
                        ..item
                    },
                )?;
            }
            Ok(())
        })
        .unwrap();
        crate::testkit::carry(&a, &b);
        assert!(outbox(&a).iter().all(|(_, i)| i.sealed_ms <= now_ms()), "sealed anew");
        assert_eq!(texts(&b), ["из будущего"]);
    }

    #[test]
    fn a_full_store_loses_something_of_everything() {
        let (_dir, a, _) = setup("full");
        // Ten photos do not push out a single letter.
        for i in 0..50 {
            carry(&a, garbage(1, i), false);
        }
        for i in 0..250 {
            carry(&a, garbage(3, i), false);
        }
        let here = whole(&a);
        assert!((0..50).all(|i| here.contains(&garbage(1, i).hash())));
        assert!(here.contains(&garbage(3, 249).hash()) && here.len() < 250);

        // Garbage takes twice the place of all letters: some of the honest ones are still here.
        for i in 0..2 * (MAX_LETTERS / ENVELOPE as u64) as u16 {
            carry(&a, garbage(2 - (i % 2) as u8, 1000 + i), false);
        }
        let here = whole(&a);
        let (stay, gone): (Vec<_>, Vec<_>) =
            (0..50).map(|i| garbage(1, i).hash()).partition(|hash| here.contains(hash));
        assert!(!stay.is_empty() && !gone.is_empty());
        // What has been pushed out is remembered: a neighbour will not bring it again.
        assert_eq!(known(&a, &gone[0]).unwrap().seq, None);

        // Of what is gone only the latest is remembered, and what is here is never forgotten.
        for i in 0..1500_u32 {
            let (hash, time_ms) = (short_hash(&[&i.to_be_bytes()]), now_ms() + u64::from(i));
            let k = Known { hash, kind: 1, seq: None, own: false, time_ms };
            let key = m::known(&a.db.name(&hash).unwrap());
            a.db.write::<_, DbError>(|t| t.put(&key, &k)).unwrap();
        }
        forget_old(&a.db).unwrap();
        assert_eq!(a.db.keys(&m::known_all()).unwrap().len(), MAX_KNOWN);
        assert!(known(&a, &short_hash(&[&1499_u32.to_be_bytes()])).is_some());
        assert_eq!(whole(&a).len(), here.len());

        // Letters with an address live for a day, the others for a week, and the memory of them longer.
        let old = |days: u64| {
            a.db.write::<_, DbError>(|t| {
                for (key, mut k) in t.scan::<Known>(&m::known_all())? {
                    k.time_ms = now_ms() - days * 86_400_000 - 1;
                    t.put(&key, &k)?;
                }
                Ok(())
            })
            .unwrap();
            forget_old(&a.db).unwrap();
            (whole(&a).len(), a.db.scan::<Known>(&m::known_all()).unwrap().is_empty())
        };
        let (left, _) = old(1);
        assert!(left < here.len() && left > 0);
        assert_eq!(old(7), (0, false));
        assert_eq!(old(8), (0, true));
    }

    /// A stranger gives a letter to one phone after another: the one that has something new to say right
    /// after it would be the one the letter is for.
    #[tokio::test]
    async fn a_receipt_does_not_follow_the_letter_at_once() {
        let (_dir, a, b) = crate::testkit::friends("quiet");
        b.send_text(1, "кому?").unwrap();
        let talk = async || {
            let (x, y) = tokio::io::duplex(1 << 16);
            let both = tokio::join!(a.sync(x, Near::Lan, true), b.sync(y, Near::Lan, false));
            both.0.unwrap().own + both.1.unwrap().own
        };
        assert_eq!(talk().await, 1);
        assert_eq!(texts(&a), ["кому?"]);
        assert!(a.live().hush.len() == 1 && !a.live().acks.is_empty() && outbox(&a).is_empty());
        // The pause of a test is over sooner than a slow computer has talked.
        let until = Instant::now() + Duration::from_secs(60);
        a.live().hush.insert(1, (until, until));
        assert_eq!(talk().await, 0, "nothing new to say");
        // Nor when it is ready for the network.
        assert!(outbox::choose(&a, 1, Duration::from_secs(1), outbox::Taker::Call).is_some());
        assert_eq!(outbox(&a).len(), 1);
        assert_eq!(talk().await, 0, "not to a neighbour");
        // The next letter puts it off, but not without end.
        let now = Instant::now();
        a.live().hush.insert(1, (now, now));
        a.hush(1).unwrap();
        assert_eq!(talk().await, 1, "the receipt");
        assert_eq!(b.status().waiting, 0);
    }

    /// A bundle names receipts at once, but only to whoever takes the file: neighbours who carry our requests wait.
    #[test]
    fn a_receipt_from_a_bundle_waits_for_its_time() {
        let (_dir, a, b) = crate::testkit::friends("quiet-file");
        b.send_text(1, "кому?").unwrap();
        a.import_bundle(&b.export_bundle().unwrap()).unwrap();
        a.hush(1).unwrap();
        // The pause of a test is over sooner than a slow computer comes to look.
        let until = Instant::now() + Duration::from_secs(60);
        a.live().hush.insert(1, (until, until));
        let carried = || a.db.scan::<Foreign>(&m::foreign_all()).unwrap().len();
        let before = carried();
        a.export_bundle().unwrap();
        assert_eq!(outbox(&a).len(), 1);
        a.set_offline(true).unwrap();
        a.live().cut = true;
        assert!(a.alone());
        let take = || outbox::choose(&a, 1, Duration::from_secs(1), outbox::Taker::Call);
        assert!(take().is_none() && outbox::waiting(&a, 1).0 == 0);
        assert!(outbox::waiting(&a, 1).1.is_some(), "but it is not forgotten");
        // Nor is its copy carried yet, as what we carry goes to every neighbour.
        assert_eq!(carried(), before);
        a.live().hush.clear();
        assert!(outbox::waiting(&a, 1).0 == 1 && take().is_some());
        // Nobody has been nearby for long: the next receipt has a time of its own.
        let old = Instant::now().checked_sub(Duration::from_secs(60)).unwrap();
        a.live().hush.insert(1, (old, old));
        a.hush(1).unwrap();
        assert!(a.live().hush.get(&1).unwrap().1 > old + Duration::from_secs(60));
        let now = Instant::now();
        a.live().hush.insert(1, (now, now.checked_sub(Duration::from_millis(1)).unwrap()));
        a.hush(1).unwrap();
        assert!(a.live().hush.get(&1).unwrap().1 > now);
    }

    /// Whoever takes the file has to hear that a letter could not be put into it.
    #[test]
    fn a_letter_that_cannot_be_read_is_not_left_out_silently() {
        let (_dir, a, _b) = crate::testkit::friends("unreadable");
        a.send_text(1, "важное").unwrap();
        a.db.write::<_, DbError>(|t| t.put(&m::contact(1), &7_u8)).unwrap();
        let known = a.db.scan(&m::known_all()).unwrap();
        assert!(matches!(a.records(SMALL, None, &known), Err(ClientError::Db(_))));
        assert!(a.export_bundle().is_err());
    }

    /// They got everything and said so, and then went away in the middle of the next round.
    #[tokio::test]
    async fn what_they_have_confirmed_counts_though_they_leave() {
        for waits in [true, false] {
            they_leave(waits).await;
        }
    }

    /// `waits` — not before they have read our list.
    async fn they_leave(waits: bool) {
        let (_dir, a, b) = crate::testkit::friends("leaves");
        a.send_text(1, "раз").unwrap();
        // So narrow that our list cannot be sent whole before they are gone.
        let (x, y) = tokio::io::duplex(if waits { 1 << 16 } else { 64 });
        let theirs = async {
            let (mut rd, mut wr) = split(y);
            let (send, recv, sum) = greet(&mut rd, &mut wr, false).await.ok().unwrap();
            let (mut tx, mut rx) =
                (Sealed { io: wr, key: send, n: 0 }, Sealed { io: rd, key: recv, n: 0 });
            let (via, own) = (Near::Lan, b.nearby_name().unwrap());
            let mut talk =
                Talk { via, own, sum, left: via.most(), letters: LETTERS, ..Talk::default() };
            assert!(b.round(&mut tx, &mut rx, &mut talk).await.unwrap());
            let lines = [&own[..], &(LETTERS as u32).to_be_bytes(), &[0; 4]].concat();
            tx.send_all(&lines).await.unwrap();
            if waits {
                rx.recv_all(MAX_RECORDS * 16).await.unwrap();
            }
        };
        let (ours, ()) = tokio::join!(a.sync(x, Near::Lan, true), theirs);
        assert_eq!(texts(&b), ["раз"]);
        assert!(ours.unwrap().given > 0);
    }

    /// They always walk apart in the middle, and every time some letters more have got across.
    #[tokio::test]
    async fn letters_before_a_break_stay() {
        let (_dir, a, b) = crate::testkit::friends("walks-away");
        for i in 0..30 {
            a.send_text(1, i.to_string()).unwrap();
        }
        let mut before = 0;
        for _ in 0..6 {
            let (x, y) = tokio::io::duplex(1 << 10);
            let (rd, wr) = split(y);
            let cut = tokio::io::join(rd.take(3 * FRAME as u64), wr);
            let (_, theirs) =
                tokio::join!(a.sync(x, Near::Lan, true), b.sync(cut, Near::Lan, false));
            let now = texts(&b).len();
            assert!(now > before && theirs.unwrap().own >= now - before, "{before}, {now}");
            assert!(before > 0 || now < 20, "not all at once: {now}");
            before = now;
            if now == 30 {
                return;
            }
        }
        panic!("only {before}");
    }

    /// Every frame is in time, but all of them together are not.
    #[tokio::test(start_paused = true)]
    async fn what_a_slow_neighbour_has_given_stays() {
        let (_dir, a, b) = crate::testkit::friends("slow-neighbour");
        for i in 0..80 {
            a.send_text(1, i.to_string()).unwrap();
        }
        let ((x, near), (far, y)) = (tokio::io::duplex(1 << 10), tokio::io::duplex(1 << 10));
        let ((mut from_a, mut to_a), (mut from_b, mut to_b)) = (split(near), split(far));
        // The greeting alone takes more than is left between our term and that of whoever has called.
        let slow = async {
            tokio::time::sleep(Duration::from_secs(15)).await;
            let mut piece = vec![0; FRAME / 4];
            while let Ok(size @ 1..) = from_a.read(&mut piece).await {
                tokio::time::sleep(Duration::from_millis(size as u64 / 2)).await;
                let Ok(()) = to_b.write_all(piece.get(..size).unwrap()).await else { break };
            }
        };
        let back = async { _ = tokio::io::copy(&mut from_b, &mut to_a).await };
        tokio::select! {
            (_, theirs) = async { tokio::join!(a.sync(x, Near::Lan, true), tokio::time::timeout(Duration::from_secs(120), b.sync(y, Near::Lan, false))) } => {
                let (now, theirs) = (texts(&b).len(), theirs.unwrap());
                assert!((1..80).contains(&now) && theirs.unwrap().own >= now, "{now}");
            }
            () = async { _ = tokio::join!(slow, back); std::future::pending().await } => {}
        }
    }

    #[test]
    fn one_visit_brings_no_more_than_its_share() {
        let (_dir, a, _) = setup("share-of-place");
        let heap = |from| (from..from + 60).map(|i| garbage(1, i)).collect::<Vec<_>>();
        let room = |size: usize| a.live().room = Some((size, Instant::now()));
        let come = |all| a.accept(all, true, &mut errand::Room::default()).unwrap();
        room(50 * ENVELOPE);
        assert_eq!(come(heap(0)).carried, 50);
        assert_eq!(come(heap(100)).carried, 0);
        // A minute later there is room again, but no more than for one visit.
        a.live().room = Some((0, Instant::now() - Duration::from_secs(30)));
        assert!((LETTERS / 2..LETTERS / 2 + 10_000).contains(&a.room()));
        a.live().room = Some((LETTERS, Instant::now() - Duration::from_secs(300)));
        assert_eq!(a.room(), LETTERS);
        room(0);
        // Two neighbours have brought the same: it is here once.
        carry(&a, garbage(1, 0), false);
        assert_eq!(whole(&a).len(), 50);
        assert_eq!(come(vec![garbage(3, 1)]).carried, 1, "a piece of a photo");
    }

    /// A contact who floods us with letters must not push out all that we carry for others.
    #[test]
    fn letters_for_us_take_the_common_place_too() {
        let (_dir, a, b) = crate::testkit::friends("own-flood");
        b.send_text(1, "мне").unwrap();
        let letters: Vec<Record> = b
            .records(SMALL, None, &[])
            .unwrap()
            .into_iter()
            .map(|o| b.fetch(o).unwrap().unwrap())
            .collect();
        let copies = || a.db.scan::<Foreign>(&m::foreign_all()).unwrap().len();
        let before = copies();
        a.live().room = Some((0, Instant::now()));
        a.accept(letters, true, &mut errand::Room::default()).unwrap();
        assert_eq!((texts(&a), copies()), (vec!["мне".to_owned()], before));
    }

    /// Taken back before anybody has carried it on: our own copy must not go either.
    #[test]
    fn the_look_at_what_was_carried_waits_for_the_change() {
        let (_dir, a, _b) = crate::testkit::friends("look");
        a.recheck_carried().unwrap();
        let written = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                a.db.write::<_, DbError>(|_| {
                    a.live().recheck = true;
                    std::thread::sleep(Duration::from_millis(100));
                    written.store(true, std::sync::atomic::Ordering::SeqCst);
                    Ok(())
                })
            });
            while !a.live().recheck {
                std::thread::yield_now();
            }
            a.recheck_carried().unwrap();
            assert!(written.load(std::sync::atomic::Ordering::SeqCst));
        });
    }

    #[test]
    fn a_letter_taken_back_is_not_carried() {
        let (_dir, a, _b) = crate::testkit::friends("withdrawn");
        let copies = || a.db.scan::<Foreign>(&m::foreign_all()).unwrap().len();
        let size = || a.db.get::<u64>(m::LETTERS_SIZE).unwrap();
        a.export_bundle().unwrap();
        let before = (copies(), size());
        a.send_text(1, "зря").unwrap();
        a.export_bundle().unwrap();
        assert_eq!(copies(), before.0 + 2, "the envelope and a request for somebody's internet");
        let seq = a.messages(1, 1).unwrap()[0].seq;
        a.remove_message(1, seq).unwrap();
        assert_eq!((copies(), size()), before);

        // In the middle of a conversation with a neighbour.
        a.send_text(1, "тоже зря").unwrap();
        let offers = a.records(SMALL, None, &a.db.scan(&m::known_all()).unwrap()).unwrap();
        a.remove_message(1, a.messages(1, 1).unwrap()[0].seq).unwrap();
        let given = offers.into_iter().filter_map(|o| a.fetch(o).unwrap()).count();
        assert_eq!((given, copies(), size()), (before.0, before.0, before.1));

        // The time to wait for them is over.
        a.send_text(1, "поздно").unwrap();
        a.export_bundle().unwrap();
        let (key, mut item) = outbox(&a).pop().unwrap();
        item.created_ms = 0;
        a.db.write::<_, DbError>(|t| t.put(&key, &item)).unwrap();
        outbox::expire(&a).unwrap();
        assert_eq!((copies(), size()), before);
    }

    #[test]
    fn an_open_request_is_not_an_errand() {
        let mut raw = garbage(2, 0).data;
        for (op, good) in [(7, true), (1, false), (3, false), (8, false)] {
            raw[32] = op;
            assert_eq!(parse_records(&[&[2][..], &raw].concat()).is_ok(), good, "{op}");
        }
    }

    #[test]
    fn sums_differ_only_where_the_lists_do() {
        let list: Vec<Hash> = (0..5000_u32).map(|i| short_hash(&[&i.to_be_bytes()])).collect();
        let key = Key::new([7; 32]);
        let (all, less) = (sums(&key, &list), sums(&key, &list[1..]));
        let differ: Vec<usize> = (0..256).filter(|i| all[*i] != less[*i]).collect();
        assert_eq!(differ, [usize::from(list[0][0])]);
        assert_eq!(sums(&key, list.iter().rev()), all);
        assert_ne!(sums(&Key::new([8; 32]), &list), all);
    }
}
