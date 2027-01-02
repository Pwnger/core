//! §14: backup. The file is opened by 24 words: the key is derived from the seed, and any change to the file shows
//! at once. It can be restored only into a new database, as a whole.
//!
//! The ratchet must not be restored from a copy: it has been used to write further, and keys would repeat. So the restored
//! client does a new handshake with every acquaintance, and they recognize each other by the `renew` key.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use msgr_guard::Secret;
use msgr_net::crypto::{Key, ZERO_NONCE, expand, h384, open, random, seal};
use zeroize::{Zeroize, Zeroizing};

use crate::client::{Client, ClientError, Options, Result, now_ms, now_secs, stand_in, today};
use crate::content::{Body as Wire, Content, PLACE, PROFILE, QUEUE, ROSTER, STORY, WATCHED};
use crate::db::{Db, DbError, Tx};
use crate::envelope::{Assembly, fragments};
use crate::handshake::{MAX_SKEW, Prekey, begun, finish, respond};
use crate::identity::{Identity, Seed};
use crate::inbox::After;
use crate::invite::Invite;
use crate::model::{
    self as m, Again, Body, Card, Contact, Download, Fading, Inbox, Message, Outgoing, Partial,
    Payload, Reactions, Settings, Stage,
};
use crate::{fading, files, groups, outbox, places, reactions, stories, tongues};

const MAGIC: &[u8; 8] = b"MSGRBK1\n";
const HEAD: usize = MAGIC.len() + 32;
/// The records are padded to a multiple of this: the size of the file does not tell how many letters there are.
const PART: usize = 64 << 10;
const SEALED: usize = PART + 16;
/// This many days we wait for an answer to the same handshake: a prekey lives for eight.
pub(crate) const KNOCK_DAYS: u32 = 6;
/// Neighbours carry letters for a week, so an old knock may come after a newer one. So many are
/// answered at once: any of them may turn out to be the one the other side still remembers.
const KNOCKS: usize = 4;

fn file_key(seed: &[u8], head: &[u8; HEAD]) -> Result<Key> {
    Ok(expand(seed, &[b"msgr/v1/backup", head])?)
}

/// The key of a part and what it authenticates: the header, its own number and whether it is the last.
fn part_key(key: &Key, head: &[u8; HEAD], index: u32, last: bool) -> Result<(Key, Vec<u8>)> {
    let key = expand(&key[..], &[b"msgr/v1/backup/part", &index.to_be_bytes()])?;
    Ok((key, [&head[..], &index.to_be_bytes(), &[last.into()]].concat()))
}

fn disk(e: std::io::Error) -> ClientError {
    DbError::from(e).into()
}

struct Writer {
    file: File,
    key: Key,
    head: [u8; HEAD],
    index: u32,
    plain: Zeroizing<Vec<u8>>,
}

impl Writer {
    fn new(mut file: File, seed: &[u8]) -> Result<Self> {
        let mut head = [0; HEAD];
        let (magic, salt) = head.split_at_mut(MAGIC.len());
        magic.copy_from_slice(MAGIC);
        salt.copy_from_slice(&random::<32>()?);
        file.write_all(&head).map_err(disk)?;
        let plain = Zeroizing::new(Vec::with_capacity(SEALED));
        Ok(Self { file, key: file_key(seed, &head)?, head, index: 0, plain })
    }

    fn put(&mut self, mut data: &[u8]) -> Result<()> {
        while !data.is_empty() {
            if self.plain.len() == PART {
                self.flush(false)?;
            }
            let (now, later) = data.split_at(data.len().min(PART - self.plain.len()));
            self.plain.extend_from_slice(now);
            data = later;
        }
        Ok(())
    }

    fn flush(&mut self, last: bool) -> Result<()> {
        self.plain.resize(PART, 0);
        let (key, aad) = part_key(&self.key, &self.head, self.index, last)?;
        self.file.write_all(&seal(&key, ZERO_NONCE, &aad, self.plain.to_vec())?).map_err(disk)?;
        // `clear` would leave the records, the seed among them, in memory.
        self.plain.zeroize();
        self.index = self.index.checked_add(1).ok_or(ClientError::TooLarge)?;
        Ok(())
    }

    /// `key(length[4] | bytes) | value(length[4] | bytes)`.
    fn record(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        for part in [key, value] {
            let len = u32::try_from(part.len()).map_err(|_| ClientError::TooLarge)?;
            self.put(&len.to_be_bytes())?;
            self.put(part)?;
        }
        Ok(())
    }

    /// A record with an empty key is the end.
    fn finish(mut self) -> Result<()> {
        self.put(&[0; 4])?;
        self.flush(true)
    }
}

struct Reader {
    file: File,
    key: Key,
    head: [u8; HEAD],
    index: u32,
    parts: u32,
    plain: Zeroizing<Vec<u8>>,
    at: usize,
}

impl Reader {
    fn new(mut file: File, seed: &[u8]) -> Result<Self> {
        let len = file.metadata().map_err(disk)?.len();
        let body = len.checked_sub(HEAD as u64).filter(|n| *n > 0);
        let body =
            body.filter(|n| n.is_multiple_of(SEALED as u64)).ok_or(ClientError::BadBackup)?;
        let parts = u32::try_from(body / SEALED as u64).map_err(|_| ClientError::TooLarge)?;
        let mut head = [0; HEAD];
        file.read_exact(&mut head).map_err(disk)?;
        if !head.starts_with(MAGIC) {
            return Err(ClientError::BadBackup);
        }
        let plain = Zeroizing::new(Vec::new());
        let mut new =
            Self { file, key: file_key(seed, &head)?, head, index: 0, parts, plain, at: 0 };
        // Wrong words show on the very first part, before a database is created.
        new.fill()?;
        Ok(new)
    }

    fn fill(&mut self) -> Result<()> {
        if self.index >= self.parts {
            return Err(ClientError::BadBackup);
        }
        let mut sealed = vec![0; SEALED];
        self.file.read_exact(&mut sealed).map_err(disk)?;
        let last = self.index + 1 == self.parts;
        let (key, aad) = part_key(&self.key, &self.head, self.index, last)?;
        let plain = open(&key, ZERO_NONCE, &aad, &sealed).map_err(|_| ClientError::BadBackup)?;
        (self.plain, self.at) = (Zeroizing::new(plain), 0);
        self.index += 1;
        Ok(())
    }

    fn field(&mut self) -> Result<Zeroizing<Vec<u8>>> {
        let mut len = [0; 4];
        for b in &mut len {
            *b = self.take(1)?.first().copied().unwrap_or_default();
        }
        self.take(u32::from_be_bytes(len) as usize)
    }

    fn take(&mut self, len: usize) -> Result<Zeroizing<Vec<u8>>> {
        let ahead = u64::from(self.parts.saturating_sub(self.index)) * PART as u64;
        if len as u64 > ahead + (self.plain.len() - self.at) as u64 {
            return Err(ClientError::BadBackup);
        }
        let mut out = Zeroizing::new(Vec::with_capacity(len));
        while out.len() < len {
            if self.at == self.plain.len() {
                self.fill()?;
            }
            let rest = self.plain.get(self.at..).unwrap_or_default();
            let now = rest.get(..rest.len().min(len - out.len())).unwrap_or_default();
            out.extend_from_slice(now);
            self.at += now.len();
        }
        Ok(out)
    }
}

/// Removes what has no place in a copy. It is undone then, the database itself does not change.
fn strip(t: &mut Tx<'_>) -> Result<()> {
    stories::strip(t)?;
    tongues::strip(t)?;
    // What is disappearing must disappear, not lie in a file.
    let (mut fades, mut faded) = (HashSet::new(), HashSet::new());
    for (key, _) in t.scan::<Fading>(&m::fading_all())? {
        let chat = key.get(1..5).and_then(|c| c.try_into().ok()).map_or(0, u32::from_be_bytes);
        if let Some(msg) = t.get::<Message>(&m::message(chat, m::seq_of(&key)))? {
            let load = match msg.body {
                Body::Media { blob, ready: false, .. } => t.get(&m::download(blob))?,
                _ => None::<Download>,
            };
            fading::erase(t, chat, &msg)?;
            if let Some(d) = load {
                // It comes again, and here it is new.
                t.del(&d.seen)?;
            }
            faded.insert((chat, msg.tag));
        }
        fades.insert(m::seq_of(&key));
    }
    // After that: a file for one look that was still coming and would disappear may come again.
    files::sweep(t, true)?;
    for (key, mut item) in t.scan::<Outgoing>(&m::outbox())? {
        // A list of a group waits for the person to look through it, see `groups::overtake`, and then a new one is made.
        let about = |raw: &[u8]| {
            matches!(raw.first(), Some(&(PLACE | QUEUE | ROSTER | STORY | WATCHED | PROFILE)))
        };
        let stale = matches!(&item.payload, Payload::Content { raw, .. } if about(raw));
        let about = |id| faded.contains(&(item.chat, id));
        // So do introductions: one of the two may have been removed since. They are asked for again.
        if stale
            || groups::introduces_somebody(&item)
            || item.once
            || item.message.is_some_and(|seq| fades.contains(&seq))
            || !faded.is_empty() && reactions::target_of(&item).is_some_and(about)
        {
            t.del(&key)?;
            if let Some(upload) = item.upload {
                t.del(&m::upload(upload))?;
            }
        } else if item.envelope.is_some() {
            (item.envelope, item.relay) = (None, None);
            item.copies.clear();
            t.put(&key, &item)?;
        }
    }
    let mut lost = Vec::new();
    for (key, part) in t.scan::<Partial>(&m::partials_all())? {
        // The timer may have been set here only, or after the first part.
        let chat = key.get(1..5).and_then(|c| c.try_into().ok()).map_or(0, u32::from_be_bytes);
        if !part.fades && fading::seconds(t, chat)? == 0 {
            continue;
        }
        t.del(&key)?;
        for (mark, id) in part.marks {
            t.del(&mark)?;
            lost.push(id);
        }
    }
    for (_, mut c) in t.scan::<Contact>(&m::contacts())? {
        // A receipt for a part that the copy does not have would leave the letter without it for ever.
        c.acks.retain(|id| !lost.contains(id));
        // A restored copy begins every session anew, and the old keys would open letters caught on their way.
        (c.ratchet, c.send) = (None, None);
        c.again.clear();
        c.link.take_if(|_| !c.restored);
        // With these we begin a new acquaintance, and nobody needs the keys of the former queues and steps.
        if c.renew.is_some() {
            c.recv.clear();
            c.assembly = Assembly::default();
            if let Stage::Invited { prekey, .. } = &mut c.stage {
                prekey.forget();
            }
        }
        c.save(t)?;
    }
    for (key, row) in t.scan::<Reactions>(&m::reactions_all())? {
        // What has come before its letter was acknowledged already, and nobody sends it once more.
        let chat = key.get(1..5).and_then(|c| c.try_into().ok()).map_or(0, u32::from_be_bytes);
        if row.lost.is_some() && (row.gone || fading::seconds(t, chat)? != 0) {
            t.del(&key)?;
        }
    }
    for (key, (_, raw)) in t.scan::<(u64, Zeroizing<Vec<u8>>)>(&m::held_all())? {
        let Ok(content) = Content::decode(&raw) else { continue };
        // Here too the timer may have been set on this side only.
        let chat = match &content.body {
            Wire::Group { group, .. } => groups::find(t, group)?.map(|g| g.id),
            _ => None,
        };
        let timed = chat.map(|chat| fading::seconds(t, chat)).transpose()?.is_some_and(|s| s != 0);
        if timed || fades_away(&content.body) {
            t.del(&key)?;
        }
    }
    // Other people's records that we carry for someone, and the trace of entry nodes.
    for prefix in [m::foreign_all(), m::known_all()] {
        for key in t.keys(&prefix)? {
            t.del(&key)?;
        }
    }
    t.del(m::LETTERS_SIZE)?;
    t.del(m::CHUNKS_SIZE)?;
    Ok(t.del(m::ENTRIES)?)
}

/// A letter for a limited time that waits for the list of its group.
fn fades_away(body: &Wire) -> bool {
    match body {
        Wire::Group { body, .. } | Wire::Reply { body, .. } => fades_away(body),
        Wire::Fading { .. } => true,
        _ => false,
    }
}

/// The counters shared by the two start over together with the session.
fn reset(c: &mut Contact) {
    (c.queue_number, c.peer_queue_number, c.told, c.place.number) = (0, 0, 0, 0);
    (c.carded, c.card.number) = (0, 0);
}

/// Starts the acquaintance over with someone we already know.
fn knock(t: &mut Tx<'_>, own: &Identity, c: &mut Contact) -> Result<Vec<(u64, Outgoing)>> {
    let secret = c.knock(&own.fingerprint())?.ok_or(ClientError::Internal)?;
    // Two of ours within one second could not be told apart by their age.
    let last = match &c.stage {
        Stage::Invited { prekey, .. } if c.restored => begun(&prekey.public)?,
        _ => 0,
    };
    let now = now_secs();
    // The clock was so far ahead that nobody took that one: the next would be refused as well.
    let last = if last > now.saturating_add(MAX_SKEW) { 0 } else { last };
    let when = now.max(last.saturating_add(1));
    let (queues, prekey) = (Invite::queues(&secret)?, Prekey::inviter(own, when)?);
    let first = fragments(1, &prekey.public)?;
    c.stage = Stage::Invited { secret, prekey, answered: None };
    (c.restored, c.created_day) = (true, today());
    (c.ratchet, c.send, c.assembly) = (None, None, Assembly::default());
    c.recv = vec![Inbox::new(queues.to_inviter, today())];
    reset(c);
    c.save(t)?;
    let mut items = Vec::new();
    for plain in first {
        let mut item = Outgoing::new(c.id, Payload::Handshake { plain }, now_ms());
        item.to = Some(queues.from_inviter.clone());
        let seq = t.next(m::COUNTER)?;
        t.put(&m::out_item(seq), &item)?;
        items.push((seq, item));
    }
    Ok(items)
}

/// The peer was away so long that the prekey expired. Returns the letters that are gone, to forget them in memory after
/// the transaction. The new ones are there at once, as in `add_item`: whoever cancels them next has to find them.
pub(crate) fn knock_again(client: &Client, t: &mut Tx<'_>, c: &mut Contact) -> Result<Vec<u64>> {
    // Neither the answer to our own invitation, for which they may come while the link is good, nor the one to their
    // return: they do not ask twice.
    let ours = c.knock(&client.fingerprint())?.map(|s| Invite::queues(&s)).transpose()?;
    let ours = ours.map(|q| q.from_inviter);
    let old = |i: &Outgoing| outbox::kind(i).is_none() && ours.is_some() && i.to == ours;
    let gone = outbox::cancel(client, t, c.id, old)?;
    let new = knock(t, &client.identity, c)?;
    let mut live = client.live();
    live.newest = new.last().map_or(live.newest, |(seq, _)| *seq);
    live.outbox.extend(new.iter().map(|(seq, item)| (*seq, outbox::Meta::of(item))));
    Ok(gone)
}

/// A handshake step from an acquaintance who restored from a copy. `false` means it is not them.
pub(crate) fn greeted(
    client: &Client,
    t: &mut Tx<'_>,
    c: &mut Contact,
    step: u8,
    msg: &[u8],
    after: &mut After,
) -> Result<bool> {
    let me = client.fingerprint();
    let Some(peer) = c.peer else { return Ok(false) };
    let Some(secret) = c.knock(&peer)? else { return Ok(false) };
    let greets = c.greets(&me);
    if !greets && !(c.restored && step == 1) {
        return Ok(false);
    }
    match step {
        1 => {
            let seen = h384(&[msg]);
            let when = begun(msg)?;
            // One already answered to the end is newer: the letters of an earlier return come late.
            let late = |a: &Again| a.pending.is_none() && a.begun > when;
            if c.again.iter().any(|a| a.seen == seen || late(a)) {
                return Ok(false);
            }
            let (answer, pending) = respond(&client.identity, &secret, &peer, msg, now_secs())?;
            if !greets {
                // Their letter of long ago, or they will soon hear that another one works.
                if groups::spare(&groups::everyone(t)?, c) {
                    return Ok(false);
                }
                // They answer ours and not we theirs. But if they did so before they came back, they know nothing of it
                // any more, and neither our last step nor theirs is awaited by anyone: so once more from the beginning.
                c.again = vec![Again { seen, begun: when, pending: None }];
                after.gone.extend(knock_again(client, t, c)?);
                return Ok(true);
            }
            // Of those answered to the end only the newest is needed: by it we know what comes late.
            let done = c.again.iter().filter(|a| a.pending.is_none()).map(|a| a.begun).max();
            c.again.retain(|a| a.pending.is_some() || Some(a.begun) == done);
            let open = c.again.iter().enumerate().filter(|(_, a)| a.pending.is_some());
            if open.clone().count() >= KNOCKS
                && let Some((at, oldest)) = open.min_by_key(|(_, a)| a.begun)
            {
                // The later the return, the more likely somebody still waits there.
                if oldest.begun >= when {
                    return Ok(false);
                }
                c.again.remove(at);
            }
            c.again.push(Again { seen, begun: when, pending: Some(pending) });
            // Our own knock goes on: this one may be old, and nobody waits for the answer to it.
            c.save(t)?;
            let to = Invite::queues(&secret)?.to_inviter;
            client.enqueue_handshake(t, c.id, &to, fragments(2, &answer)?)?;
        }
        3 if c.again.iter().any(|a| a.pending.is_some()) => {
            // Up to this line the old session was working: the third step cannot be forged without the keys.
            let fits = c.again.iter().find_map(|a| {
                let session = finish(a.pending.as_ref()?, msg).ok()?;
                Some((session, a.begun))
            });
            let (session, when) = fits.ok_or(ClientError::BadInput)?;
            // They may have come back twice, and the letters of the first time come late: a session
            // may be replaced only by one begun after it.
            for a in &mut c.again {
                a.pending.take_if(|_| a.begun <= when);
            }
            let newer = c.again.iter().any(|a| a.pending.is_some());
            (c.ratchet, c.send) = (Some(session.ratchet), Some(session.send));
            c.recv = vec![Inbox::new(session.recv, today())];
            (c.stage, c.restored, c.made) = (Stage::Active, false, t.next(m::COUNTER)?);
            crate::inbox::inherit_verification(t, c)?;
            // Their mailbox may be one the copy knows nothing of, and they are silent until our first letter. They are
            // here now and fetch it themselves, and then say where they read.
            c.place.mailbox = None;
            reset(c);
            c.save(t)?;
            let old = |i: &Outgoing| match outbox::kind(i) {
                None => !newer,
                kind => matches!(kind, Some(PLACE | QUEUE)),
            };
            after.gone.extend(outbox::cancel(client, t, c.id, old)?);
            groups::whole_again(client, t, c.id, after)?;
            outbox::reseal(client, t, c.id)?;
            groups::remind_again(client, t, c, after)?;
            client.live().recheck = true;
            // The very first letter will prove to them that it is us.
            after.gone.extend(places::tell(client, t, c)?);
            (after.ready, after.tend, after.renew) = (Some(c.id), true, true);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

impl Client {
    /// Puts everything except disappearing letters into an encrypted file. The previous copy under this name stays
    /// intact until the new one is on disk.
    pub fn export_backup(&self, to: &Path) -> Result<()> {
        self.write_out(to, |file| {
            let mut out = self.identity.root(|seed| Writer::new(file, seed))?;
            self.db.after(strip, |key, value| out.record(key, value))?;
            out.finish()
        })
    }

    /// A new database from a copy. A file with other words, truncated or changed, creates no database.
    pub fn restore(
        path: &Path,
        password: &str,
        seed: &Seed,
        from: &Path,
        options: Options,
    ) -> Result<Self> {
        let db = read(from, seed, |first| Db::create(path, password, stand_in, first))?;
        Self::load(db, options)
    }
}

/// Fills the database that `create` makes with the backup `from`.
pub(crate) fn read(
    from: &Path,
    seed: &Seed,
    create: impl FnOnce(
        &mut dyn FnMut(&mut Tx<'_>) -> std::result::Result<(), DbError>,
    ) -> std::result::Result<Db, DbError>,
) -> Result<Db> {
    let from = files::open_file(from)?;
    let mut input = seed.with(|seed| Reader::new(from, seed))?;
    let own = Identity::from_seed(seed)?;
    let mut fault = None;
    let made = create(&mut |t| {
        fill(t, &mut input, &own, seed).map_err(|e| {
            fault = Some(e);
            DbError::Damaged
        })
    });
    made.map_err(|e| fault.unwrap_or(ClientError::Db(e)))
}

fn fill(t: &mut Tx<'_>, input: &mut Reader, own: &Identity, seed: &Seed) -> Result<()> {
    loop {
        let key = input.field()?;
        if key.is_empty() {
            break;
        }
        let value = input.field()?;
        t.put_plain(&key, value.to_vec())?;
    }
    let tail = input.plain.get(input.at..).unwrap_or_default();
    if input.index != input.parts || tail.iter().any(|b| *b != 0) {
        return Err(ClientError::BadBackup);
    }
    let mut s: Settings = t.get(m::SETTINGS)?.ok_or(ClientError::BadBackup)?;
    if t.get::<Key>(m::SEED)?.is_none_or(|own| seed.with(|seed| *own != *seed)) {
        return Err(ClientError::BadBackup);
    }
    s.addresses.look_ahead(s.direct);
    // Whether neighbours may see this device and use its internet is decided on it anew.
    s.offline = false;
    t.del(m::SHARE)?;
    t.put(m::SETTINGS, &s)?;
    if !t.has(m::CARD)? {
        // Something may have been said after the copy was made: with a number of its own the empty one replaces it.
        t.put(m::CARD, &Card { number: 1, ..Default::default() })?;
    }
    let known = t.scan::<Contact>(&m::contacts())?.into_iter().map(|(_, c)| c);
    let mut known: Vec<Contact> = known.filter(|c| c.renew.is_some()).collect();
    let mut ids = HashMap::new();
    for c in &mut known {
        c.link = match &c.stage {
            Stage::Invited { secret, .. } if !c.restored => Some(secret.clone()),
            _ => c.link.take().filter(|_| c.restored),
        };
        let step = c.link.as_ref().map(Invite::queues).transpose()?;
        ids.insert(c.id, step.map(|q| q.from_inviter));
    }
    for (key, item) in t.scan::<Outgoing>(&m::outbox())? {
        let Some(step) = ids.get(&item.contact) else { continue };
        let last = item.to.is_some() && item.to == *step;
        if outbox::kind(&item).is_none() && !last {
            t.del(&key)?;
        }
    }
    for mut c in known {
        // A session begun before the copy may have been used already: its keys must not repeat.
        c.again.clear();
        knock(t, own, &mut c)?;
    }
    groups::overtake(t, &own.fingerprint())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::model::{Body, Group, MessageStatus, Standing, Upload};
    use crate::offline::Record;
    use crate::testkit::{Dir, bundle, carry, change, friends, options, outbox, people, texts};

    fn seed(c: &Client) -> Seed {
        Seed::from_words(&c.words("x").unwrap()).unwrap()
    }

    /// A new phone with copy `c`, made just now or earlier.
    fn back(dir: &Dir, name: &str, seed: &Seed) -> Arc<Client> {
        let path = dir.0.join(name);
        Arc::new(Client::restore(&path, "y", seed, &dir.0.join("copy"), options(dir)).unwrap())
    }

    fn talk(a: &Client, b: &Client) {
        for _ in 0..6 {
            carry(a, b);
            carry(b, a);
        }
    }

    #[test]
    fn the_history_comes_back_and_the_talk_goes_on() {
        let (dir, a, b) = friends("backup");
        a.send_text(1, "до копии").unwrap();
        carry(&a, &b);
        b.send_text(1, "ответ").unwrap();
        carry(&b, &a);
        a.set_verified(1, true).unwrap();
        a.set_draft(1, "черновик").unwrap();
        a.hide(1, "тихий омут").unwrap();
        let copy = dir.0.join("copy");
        a.export_backup(&copy).unwrap();
        // After the copy the ratchet moved on.
        for n in 0..5 {
            a.send_text(1, format!("после {n}")).unwrap();
            carry(&a, &b);
            b.send_text(1, format!("да {n}")).unwrap();
            carry(&b, &a);
        }
        let own = seed(&a);
        drop(a);
        b.send_text(1, "ты где?").unwrap();

        // The same copy can be restored twice.
        for turn in ["раз", "два"] {
            let a = back(&dir, turn, &own);
            assert!(a.contacts().unwrap().is_empty() && a.reveal("тихий омут").unwrap());
            let person = &a.contacts().unwrap()[0];
            assert!(person.verified && person.confirmed, "the acquaintance is not lost");
            assert_eq!(a.draft(1).unwrap().text, "черновик");
            assert_eq!(a.safety_code(1).unwrap(), b.safety_code(1).unwrap());
            assert_eq!(texts(&a), ["ответ"]);
            a.send_text(1, turn).unwrap();
            talk(&a, &b);
            b.send_text(1, "слышу").unwrap();
            talk(&b, &a);
            assert!(
                texts(&b).contains(&turn.to_owned()) && texts(&a).contains(&"слышу".to_owned())
            );
            assert!(b.contacts().unwrap()[0].confirmed);
            assert_eq!(b.contacts().unwrap().len(), 1, "there is no second contact");
            let sent = |c: &Client| c.messages(1, 1).unwrap().pop().unwrap().status;
            assert_eq!(sent(&b), MessageStatus::Delivered);
        }
        let b_heard = texts(&b).iter().filter(|t| *t == "до копии").count();
        assert_eq!(b_heard, 1, "no repeats");
    }

    /// Both lost their phones, and both have old copies.
    #[test]
    fn both_come_back() {
        let (dir, a, b) = friends("backup-both");
        let (one, two) = (seed(&a), seed(&b));
        a.export_backup(&dir.0.join("copy")).unwrap();
        let a = back(&dir, "a2", &one);
        b.export_backup(&dir.0.join("copy")).unwrap();
        let b = back(&dir, "b2", &two);
        talk(&a, &b);
        a.send_text(1, "оба здесь").unwrap();
        b.send_text(1, "и я").unwrap();
        talk(&a, &b);
        assert_eq!((texts(&a), texts(&b)), (vec!["и я".into()], vec!["оба здесь".into()]));
    }

    /// Both came back, and one of them knocks again while the answer to the other is still on its way.
    #[test]
    fn knocking_again_keeps_the_answer_to_the_other() {
        let (dir, a, b) = friends("backup-again");
        let again = |c: &Client, name: &str| {
            let copy = dir.0.join("copy");
            _ = std::fs::remove_file(&copy);
            c.export_backup(&copy).unwrap();
            back(&dir, name, &seed(c))
        };
        let (a, b) = (again(&a, "a2"), again(&b, "b2"));
        // Only this one answers.
        let (one, other) = if a.fingerprint() > b.fingerprint() { (&a, &b) } else { (&b, &a) };
        carry(other, one);
        let knock = |t: &mut Tx<'_>| knock_again(one, t, &mut Contact::load(t, 1)?.unwrap());
        let gone = one.db.write(knock).unwrap();
        After { gone, ..After::default() }.done(one);
        talk(one, other);
        one.send_text(1, "слышно?").unwrap();
        talk(one, other);
        assert_eq!(texts(other), ["слышно?"]);
    }

    /// The other one came back later too, and what they had answered to our return before that comes only now.
    #[test]
    fn a_late_answer_to_us_keeps_ours_to_the_other() {
        for turned in [false, true] {
            let (dir, a, b) = friends(&format!("backup-crossed-{turned}"));
            let again = |c: &Client, name: &str| {
                let copy = dir.0.join("copy");
                _ = std::fs::remove_file(&copy);
                c.export_backup(&copy).unwrap();
                back(&dir, name, &seed(c))
            };
            let (one, other) =
                if (a.fingerprint() > b.fingerprint()) != turned { (a, b) } else { (b, a) };
            let one = again(&one, "one");
            carry(&one, &other);
            let late = other.export_bundle().unwrap();
            let other = again(&other, "other");
            if turned {
                one.import_bundle(&late).unwrap();
            }
            carry(&other, &one);
            one.import_bundle(&late).unwrap();
            talk(&one, &other);
            other.send_text(1, "слышно?").unwrap();
            talk(&one, &other);
            one.send_text(1, "да").unwrap();
            talk(&one, &other);
            assert_eq!((&*texts(&one)[0], &*texts(&other)[0]), ("слышно?", "да"), "{turned}");
        }
    }

    /// The same copy was opened many times: whoever did it last still waits for us.
    #[test]
    fn the_newest_return_is_not_pushed_out_by_older_ones() {
        let (dir, a, b) = friends("backup-many");
        a.set_offline(true).unwrap();
        a.set_share(true).unwrap();
        a.export_backup(&dir.0.join("copy")).unwrap();
        let early = back(&dir, "early", &seed(&a));
        let nearby = |c: &Client| (c.offline().unwrap(), c.share().unwrap().on);
        assert_eq!((nearby(&a), nearby(&early)), ((true, true), (false, false)), "chosen anew");
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let late = back(&dir, "late", &seed(&a));
        carry(&late, &b);
        crate::testkit::change(&b, |c| {
            let newest = c.again.pop().unwrap();
            let other = |n: u8, pending| Again {
                seen: msgr_net::crypto::Bytes([n; 48]),
                begun: newest.begun - 100 * u32::from(n),
                pending,
            };
            let open = |n| other(n, newest.pending.clone());
            c.again = vec![other(9, None), newest.clone(), open(3), open(2), open(1)];
        });
        let open = || {
            let all = crate::testkit::contact(&b).again;
            all.iter().filter(|a| a.pending.is_some()).map(|a| a.begun).collect::<Vec<_>>()
        };
        let newest = open().into_iter().max();
        carry(&early, &b);
        assert_eq!((open().len(), open().into_iter().max()), (KNOCKS, newest));
        talk(&late, &b);
        late.send_text(1, "это я").unwrap();
        talk(&late, &b);
        assert_eq!(texts(&b), ["это я"]);
    }

    #[test]
    fn a_changed_or_foreign_file_opens_nothing() {
        let (dir, a, b) = friends("backup-bad");
        a.send_media(1, vec![7; 150_000], crate::model::Kind::Voice { ms: 5 }).unwrap();
        a.set_timer(1, 60).unwrap();
        a.send_text(1, "исчезнет").unwrap();
        let (copy, path) = (dir.0.join("copy"), dir.0.join("new"));
        a.export_backup(&copy).unwrap();
        assert_eq!(a.messages(1, 9).unwrap().len(), 3, "the database itself did not change");
        let restore = |seed: &Seed| {
            let new = Client::restore(&path, "y", seed, &copy, options(&dir));
            assert!(new.is_ok() || !path.exists());
            new
        };
        assert_eq!(restore(&seed(&b)).err(), Some(ClientError::BadBackup), "wrong words");
        let folder = Client::restore(&path, "y", &seed(&a), &dir.0, options(&dir));
        assert_eq!(folder.err(), Some(ClientError::NotFound));
        let good = std::fs::read(&copy).unwrap();
        assert!(good.len() > HEAD + 2 * SEALED && (good.len() - HEAD).is_multiple_of(SEALED));
        let mut swapped = good.clone();
        swapped[HEAD..HEAD + 2 * SEALED].rotate_left(SEALED);
        let mut bad = vec![swapped, good[..good.len() - SEALED].to_vec(), good[..HEAD].to_vec()];
        bad.extend([good[..good.len() - 1].to_vec(), [&good[..], &good[HEAD..]].concat()]);
        for at in [0, 9, HEAD, HEAD + SEALED + 5, good.len() - 1] {
            let mut one = good.clone();
            one[at] ^= 1;
            bad.push(one);
        }
        for (n, raw) in bad.iter().enumerate() {
            std::fs::write(&copy, raw).unwrap();
            assert_eq!(restore(&seed(&a)).err(), Some(ClientError::BadBackup), "{n}");
        }
        std::fs::write(&copy, &good).unwrap();
        let new = restore(&seed(&a)).unwrap();
        let all = new.messages(1, 9).unwrap();
        assert!(matches!(all[0].body, Body::Media { blob, .. }
            if new.media(blob).unwrap() == Some(vec![7; 150_000])));
        assert!(
            all.iter().all(|m| m.body != Body::Text("исчезнет".into())),
            "disappearing data in the file"
        );
        assert_eq!(new.timer(1).unwrap(), 60);
    }

    /// The owner with an old copy goes on running the group, and the member learns everything again from it.
    #[test]
    fn a_new_copy_never_costs_the_old_one() {
        let (dir, a, _b) = friends("backup-over");
        let copy = dir.0.join("copy");
        a.export_backup(&copy).unwrap();
        let first = std::fs::read(&copy).unwrap();
        a.export_backup(&copy).unwrap();
        assert_ne!(std::fs::read(&copy).unwrap(), first, "a new copy has its own salt");
        // A copy cannot be put over the database itself, even by a roundabout path, and a failure leaves no traces.
        let own = dir.0.join("0");
        assert!(own.exists());
        for path in [own.clone(), dir.0.join("net/../0")] {
            assert_eq!(a.export_backup(&path).err(), Some(ClientError::BadInput));
        }
        let folder = dir.0.join("folder");
        std::fs::create_dir(&folder).unwrap();
        assert!(a.export_backup(&folder).is_err() && a.contacts().unwrap().len() == 1);
        let names = std::fs::read_dir(&dir.0).unwrap().flatten().map(|e| e.file_name());
        assert!(!names.into_iter().any(|n| n.to_string_lossy().ends_with(".part")));
    }

    /// Parts of a long letter that we confirmed after the copy are lost here: it comes again whole.
    #[test]
    fn a_half_confirmed_letter_comes_again_whole() {
        half_confirmed(false);
        half_confirmed(true);
    }

    /// `both` — the sender comes back too, from a copy that already has the receipts in it.
    fn half_confirmed(both: bool) {
        let (dir, a, b) = friends("backup-parts");
        // Of two who have come back it is the greater one who answers: here the sender has to begin.
        let (a, b) = if b.fingerprint() < a.fingerprint() { (a, b) } else { (b, a) };
        a.export_backup(&dir.0.join("copy")).unwrap();
        let long = "слово ".repeat(700);
        b.send_text(1, long.trim()).unwrap();
        b.export_bundle().unwrap();
        let mut parts: Vec<_> = outbox(&b).into_iter().filter_map(|(_, i)| i.envelope).collect();
        parts.pop();
        let parts: Vec<_> = parts.into_iter().map(|data| Record { kind: 1, data }).collect();
        a.import_bundle(&bundle(&parts)).unwrap();
        carry(&a, &b);
        assert_eq!((outbox(&b).len(), texts(&a).len()), (1, 0));
        let own = seed(&a);
        drop(a);
        let a = back(&dir, "parts", &own);
        let b = if both {
            b.export_backup(&dir.0.join("copy")).unwrap();
            back(&dir, "sender", &seed(&b))
        } else {
            b
        };
        talk(&a, &b);
        assert_eq!(texts(&a), [long.trim()]);
        assert_eq!(b.messages(1, 1).unwrap()[0].status, MessageStatus::Delivered);
    }

    #[test]
    fn letters_for_a_time_leave_nothing_in_the_copy() {
        let (dir, a, b) = friends("backup-fades");
        b.send_text(1, "останется").unwrap();
        b.set_timer(1, 60).unwrap();
        b.send_text(1, "исчезнет").unwrap();
        carry(&b, &a);
        assert_eq!(a.contacts().unwrap()[0].unread, 2);
        let text = |s: &str| Box::new(Wire::Text { part: 0, parts: 1, bytes: s.into() });
        let hold = |n: u8, group, body| {
            let list = msgr_net::crypto::Bytes([0; 48]);
            let body = Wire::Group { group, epoch: 9, list, body };
            let mut id = [n; 16];
            id[15] = 0;
            let letter = Content { id, time_ms: now_ms(), body };
            a.db.write(|t| groups::hold(&a, t, &mut crate::testkit::contact(&a), &letter)).unwrap();
        };
        hold(1, [1; 32], text("дождётся списка"));
        hold(2, [2; 32], Box::new(Wire::Fading { seconds: 60, body: text("не дождётся") }));
        // The timer is known to this side only.
        let id = a.create_group("Поход", "Анна").unwrap();
        a.set_timer(id, 60).unwrap();
        let ours = a.db.get::<Group>(&m::group(id)).unwrap().unwrap();
        hold(3, ours.group, text("и это не дождётся"));
        let early = crate::model::Reaction {
            peer: b.fingerprint(),
            said: crate::model::Said::Smile("👍".into()),
            time_ms: 1,
            id: [7; 16],
        };
        a.db.write(|t| reactions::put(t, 1, &[5; 16], early, false, &mut After::default()))
            .unwrap();
        // Neither are the keys of the session there: they would open what was caught on its way.
        let look = |t: &mut Tx<'_>| -> Result<()> {
            assert!(Contact::load(t, 1)?.unwrap().ratchet.is_some());
            strip(t)?;
            let c = Contact::load(t, 1)?.unwrap();
            assert!(c.ratchet.is_none() && c.send.is_none() && c.again.is_empty());
            assert!(t.keys(&m::reactions_all())?.is_empty());
            Err(ClientError::NotFound)
        };
        assert_eq!(a.db.write(look), Err(ClientError::NotFound));
        a.export_backup(&dir.0.join("copy")).unwrap();
        let new = back(&dir, "fades", &seed(&a));
        assert_eq!((texts(&new), new.contacts().unwrap()[0].unread), (vec!["останется".into()], 1));
        assert_eq!(new.db.keys(&m::held_all()).unwrap().len(), 1);
        assert_eq!(a.contacts().unwrap()[0].unread, 2, "here nothing has changed");
    }

    /// Half of a letter that is to disappear is not in the copy, and neither is the memory of having it.
    #[test]
    fn what_was_to_disappear_and_was_on_its_way_comes_again() {
        half_of_it(true);
    }

    /// The same if only we have set the timer, and only now.
    #[test]
    fn half_of_a_letter_from_before_the_timer_comes_again() {
        half_of_it(false);
    }

    fn half_of_it(theirs: bool) {
        let (dir, a, b) = friends(&format!("backup-half-{theirs}"));
        if theirs {
            b.set_timer(1, 3600).unwrap();
        }
        talk(&a, &b);
        let long = "слово ".repeat(700);
        b.send_text(1, long.trim()).unwrap();
        b.send_media(1, vec![7; 60_000], crate::model::Kind::Voice { ms: 5 }).unwrap();
        if theirs {
            let once = crate::model::Kind::Voice { ms: 6 };
            b.answer_media(1, None, vec![8; 60_000], once, true).unwrap();
        }
        b.export_bundle().unwrap();
        // The files have not come, nor has the first part of the text.
        let letters = outbox(&b).into_iter().filter(|(_, i)| i.message.is_some()).skip(1);
        let letters: Vec<_> =
            letters.map(|(_, i)| Record { kind: 1, data: i.envelope.unwrap() }).collect();
        a.import_bundle(&bundle(&letters)).unwrap();
        assert!(texts(&a).is_empty() && !crate::testkit::contact(&a).acks.is_empty());
        if !theirs {
            a.set_timer(1, 3600).unwrap();
        }
        a.export_backup(&dir.0.join("copy")).unwrap();
        let a = back(&dir, "half", &seed(&a));
        assert!(a.db.keys(&m::partials_all()).unwrap().is_empty());
        assert!(crate::testkit::contact(&a).acks.is_empty());
        talk(&a, &b);
        assert_eq!(texts(&a), [long.trim()]);
        let whole = |m: &Message| matches!(m.body, Body::Media { ready: true, .. });
        let all = a.messages(1, 9).unwrap();
        assert_eq!(all.iter().filter(|m| whole(m)).count(), 1 + usize::from(theirs));
        let ours = b.messages(1, 9).unwrap().into_iter().filter(|m| m.outgoing);
        let ours: Vec<_> = ours.filter(|m| !matches!(m.body, Body::Timer(_))).collect();
        assert_eq!(ours.len(), 2 + usize::from(theirs));
        assert!(ours.iter().all(|m| m.status == MessageStatus::Delivered));
    }

    /// The copy knows nothing of what came after it, and the numbers the leader gives out must be newer all the
    /// same.
    /// The copy was made when they had answered our link and had not got the last step of the handshake yet.
    #[test]
    fn an_invitation_almost_accepted_goes_on() {
        let (dir, a, b) = crate::testkit::setup("backup-link");
        let (_, link) = a.invite("Борис").unwrap();
        b.join(&link, "Анна").unwrap();
        carry(&a, &b);
        carry(&b, &a);
        a.export_backup(&dir.0.join("copy")).unwrap();
        let own = seed(&a);
        let old = back(&dir, "once", &own);
        old.export_backup(&dir.0.join("again")).unwrap();
        std::fs::rename(dir.0.join("again"), dir.0.join("copy")).unwrap();
        let old = back(&dir, "twice", &own);
        // Days later we knock anew, and the answer to the invitation still waits for them.
        let gone = old.db.write(|t| {
            let mut c = Contact::load(t, 1)?.unwrap();
            let gone = knock_again(&old, t, &mut c)?;
            let steps =
                outbox::of(&old, t, 1)?.iter().filter(|(seq, _)| !gone.contains(seq)).count();
            assert!(steps > 1, "whoever cancels them finds them");
            Ok::<_, ClientError>(gone)
        });
        let gone = gone.unwrap();
        old.live().outbox.retain(|seq, _| !gone.contains(seq));
        let unproven = || b.book().unwrap().routes[&1].unproven;
        talk(&old, &b);
        assert!(!unproven(), "they have learned our place");
        old.send_text(1, "привет").unwrap();
        b.send_text(1, "и тебе").unwrap();
        talk(&old, &b);
        assert_eq!((texts(&old), texts(&b)), (vec!["и тебе".into()], vec!["привет".into()]));
    }

    /// The copy has no keys that would open what was caught on its way, not even those of a step under way.
    #[test]
    fn a_copy_has_no_keys_of_queues_and_steps() {
        let (dir, a, b) = friends("backup-keys");
        a.export_backup(&dir.0.join("copy")).unwrap();
        let own = seed(&a);
        drop(a);
        let a = back(&dir, "back", &own);
        // The one whose invitation is still open needs its keys.
        a.invite("Вера").unwrap();
        carry(&a, &b);
        carry(&b, &a);
        let mut all = Vec::new();
        let _ = a.db.write(|t| {
            strip(t)?;
            all = t.scan::<Contact>(&m::contacts())?;
            Err::<(), _>(ClientError::NotFound)
        });
        let keys = |c: &Contact| {
            let Stage::Invited { prekey, .. } = &c.stage else { panic!("a step is under way") };
            let whole = postcard::to_allocvec(prekey).unwrap().len();
            (c.recv.len(), whole > prekey.public.len() + 8)
        };
        assert_eq!(all.iter().map(|(_, c)| keys(c)).collect::<Vec<_>>(), [(0, false), (1, true)]);
    }

    /// Having answered, they may come for our last step only days later. A new beginning would break it off.
    #[test]
    fn whoever_has_answered_is_awaited_longer() {
        let (dir, a, b) = friends("backup-slow");
        a.export_backup(&dir.0.join("copy")).unwrap();
        let own = seed(&a);
        drop(a);
        let a = back(&dir, "back", &own);
        let state = |a: &Client| {
            let c = a.db.get::<Contact>(&m::contact(1)).unwrap().unwrap();
            let Stage::Invited { prekey, answered, .. } = c.stage else {
                panic!("through already")
            };
            (prekey.public, answered.is_some())
        };
        let first = state(&a);
        // Not once in ten days has this program been open.
        let later = |a: &Client, days: u32| places::renew(a, today() + days).unwrap();
        later(&a, KNOCK_DAYS - 1);
        assert!(state(&a) == first && !first.1);
        // The answer comes on the last of these days.
        change(&a, |c| c.created_day -= KNOCK_DAYS - 1);
        carry(&a, &b);
        carry(&b, &a);
        let answered = state(&a);
        assert!(answered.1);
        later(&a, KNOCK_DAYS);
        later(&a, 14);
        assert!(state(&a) == answered, "the last step is still on its way");
        talk(&a, &b);
        b.send_text(1, "дошло").unwrap();
        talk(&a, &b);
        assert_eq!(texts(&a), ["дошло"]);
    }

    /// They have come back before the first letter by which we would have known that they are through.
    #[test]
    fn an_invited_one_may_come_back_at_once() {
        comes_back_early("backup-early", false);
        // Their first letter from before the return comes after the return itself.
        comes_back_early("backup-early-late", true);
    }

    fn comes_back_early(name: &str, late: bool) {
        let (dir, a, b) = crate::testkit::setup(name);
        let (id, link) = a.invite("Борис").unwrap();
        b.join(&link, "Анна").unwrap();
        for _ in 0..2 {
            carry(&a, &b);
            let step4 = b.contacts().unwrap()[0].confirmed;
            if step4 {
                break;
            }
            carry(&b, &a);
        }
        assert!(b.contacts().unwrap()[0].confirmed && !a.contacts().unwrap()[0].confirmed);
        b.export_backup(&dir.0.join("copy")).unwrap();
        let first = b.export_bundle().unwrap();
        let b = back(&dir, "b2", &seed(&b));
        if late {
            carry(&b, &a);
            a.import_bundle(&first).unwrap();
            assert!(a.contacts().unwrap()[0].confirmed);
        }
        talk(&a, &b);
        a.send_text(id, "привет").unwrap();
        b.send_text(1, "и тебе").unwrap();
        talk(&a, &b);
        assert_eq!((texts(&a), texts(&b)), (vec!["и тебе".into()], vec!["привет".into()]));
    }

    #[test]
    fn a_leader_with_an_old_copy_goes_on() {
        let (dir, a, b) = friends("leader");
        let second = || std::thread::sleep(std::time::Duration::from_millis(1100));
        let g = a.create_group("Поход", "Анна").unwrap();
        let theirs = || b.groups().unwrap()[0].clone();
        let there = |c: &Client| c.groups().unwrap()[0].members.len();
        a.export_backup(&dir.0.join("copy")).unwrap();
        a.invite_to_group(g, 1).unwrap();
        a.export_backup(&dir.0.join("asked")).unwrap();
        talk(&a, &b);
        b.join_group(theirs().id, "Борис").unwrap();
        talk(&a, &b);
        assert_eq!((there(&a), there(&b)), (2, 2));

        // Before the invitation: whoever is not in the group any more learns of it and can be invited again.
        let own = seed(&a);
        let old = back(&dir, "before", &own);
        let epoch = |c: &Client| c.db.get::<Group>(&m::group(g)).unwrap().unwrap().epoch;
        talk(&old, &b);
        b.send_text(theirs().id, "вы здесь?").unwrap();
        talk(&old, &b);
        assert_eq!(theirs().standing, Standing::Out);
        second();
        old.invite_to_group(g, 1).unwrap();
        talk(&old, &b);
        assert_eq!(theirs().standing, Standing::Invited);
        b.join_group(theirs().id, "Борис").unwrap();
        talk(&old, &b);
        assert_eq!((there(&old), there(&b)), (2, 2));

        // Once more from a copy where they have not answered yet, and since then they were invited anew: they answer
        // again by themselves, and what they have written waits for that.
        std::fs::rename(dir.0.join("asked"), dir.0.join("copy")).unwrap();
        // The numbers go by the clock, and the former leader has used up a few of the next seconds.
        (0..3).for_each(|_| second());
        let last = back(&dir, "asked", &own);
        assert!(epoch(&last) > epoch(&old), "the same copy must not give the same numbers");
        assert!(last.groups().unwrap()[0].unsure, "since then they may have come and been removed");
        talk(&last, &b);
        b.send_text(theirs().id, "я здесь").unwrap();
        talk(&last, &b);
        talk(&last, &b);
        assert_eq!((there(&last), there(&b)), (2, 2));
        let got = last.messages(g, 9).unwrap();
        assert!(got.iter().any(|m| m.body == Body::Text("я здесь".into())));
        last.confirm_group(g).unwrap();
        talk(&last, &b);
        // They have a newer list than the leader who came back from the same copy once more.
        b.db.write(|t| {
            let mut mine = Group::load(t, theirs().id)?.unwrap();
            mine.epoch += 1 << 17;
            mine.save(t)
        })
        .unwrap();
        b.send_text(theirs().id, "у меня новее").unwrap();
        talk(&last, &b);
        assert!(epoch(&last) > epoch(&old) + (1 << 17));
        // One more within the same hour waits for the next.
        let before = epoch(&last);
        b.db.write(|t| {
            let mut mine = Group::load(t, theirs().id)?.unwrap();
            mine.epoch = before + 1000;
            mine.save(t)
        })
        .unwrap();
        b.send_text(theirs().id, "и ещё новее").unwrap();
        talk(&last, &b);
        assert_eq!(epoch(&last), before);
        last.live().caught_up.clear();
        groups::tend(&last).unwrap();
        assert!(epoch(&last) > before + 1000);
        talk(&last, &b);
        b.remove_group(theirs().id).unwrap();
        talk(&last, &b);
        assert_eq!(there(&last), 1, "and may leave");

        // From a copy where they are a member, but since then they have left and come back: they can still be removed.
        let enter = |lead: &Client| {
            second();
            lead.invite_to_group(g, 1).unwrap();
            talk(lead, &b);
            b.join_group(theirs().id, "Борис").unwrap();
            talk(lead, &b);
            assert_eq!((there(lead), there(&b)), (2, 2));
        };
        enter(&last);
        let copy = dir.0.join("copy");
        std::fs::remove_file(&copy).unwrap();
        last.export_backup(&copy).unwrap();
        last.remove_member(g, &b.fingerprint()).unwrap();
        talk(&last, &b);
        enter(&last);
        let newest = back(&dir, "member", &own);
        talk(&newest, &b);
        newest.remove_member(g, &b.fingerprint()).unwrap();
        talk(&newest, &b);
        assert_eq!(theirs().standing, Standing::Out);
    }

    #[test]
    fn nothing_may_follow_the_end_of_the_copy() {
        let (dir, a, _b) = friends("backup-tail");
        let copy = dir.0.join("copy");
        let write = |extra: &[u8], long: u32| {
            let file = File::create(&copy).unwrap();
            let mut out = seed(&a).with(|seed| Writer::new(file, seed)).unwrap();
            a.db.after(|_| Ok(()), |key, value| out.record(key, value)).unwrap();
            out.put(&long.to_be_bytes()).unwrap();
            out.put(extra).unwrap();
            out.flush(true).unwrap();
        };
        let restore =
            || Client::restore(&dir.0.join("new"), "y", &seed(&a), &copy, options(&dir)).err();
        write(&[1], 0);
        assert_eq!(restore(), Some(ClientError::BadBackup), "bytes after the end");
        write(&[], u32::MAX);
        assert_eq!(restore(), Some(ClientError::BadBackup), "a field longer than the file");
        write(&[], 0);
        assert_eq!(restore(), None);
    }

    /// Strangers carry letters for a week: a knock from the time before may come to someone who has
    /// just come back from a copy too and does not remember it.
    #[test]
    fn an_old_knock_changes_nothing() {
        let (dir, a, b) = friends("old-knock");
        // Of two who have come back it is the greater one who answers.
        let (a, b) = if a.fingerprint() < b.fingerprint() { (a, b) } else { (b, a) };
        let (copy_a, copy_b) = (dir.0.join("copy-a"), dir.0.join("copy-b"));
        a.export_backup(&copy_a).unwrap();
        let again = |name: &str, of: &Client, copy: &Path| {
            Arc::new(
                Client::restore(&dir.0.join(name), "y", &seed(of), copy, options(&dir)).unwrap(),
            )
        };
        let a2 = again("a2", &a, &copy_a);
        let old = a2.export_bundle().unwrap();
        talk(&a2, &b);
        b.export_backup(&copy_b).unwrap();
        let hear = |a: &Client, b: &Client, word: &str| {
            talk(a, b);
            a.send_text(1, word).unwrap();
            b.send_text(1, word).unwrap();
            talk(a, b);
            assert!([a, b].iter().all(|c| texts(c).last().is_some_and(|t| t == word)), "{word}");
        };
        // The old knock comes before anything else.
        let b2 = again("b2", &b, &copy_b);
        b2.import_bundle(&old).unwrap();
        hear(&a2, &b2, "раз");
        // The old one comes between the answer to the new one and the last step.
        let (a3, b3) = (again("a3", &a, &copy_a), again("b3", &b, &copy_b));
        carry(&a3, &b3);
        b3.import_bundle(&old).unwrap();
        hear(&a3, &b3, "два");
    }

    /// The same copy was opened twice, and the last steps come in any order: the later one stays.
    #[test]
    fn of_two_who_came_back_the_later_one_stays() {
        for early_first in [true, false] {
            let (dir, a, b) = friends(&format!("twice-{early_first}"));
            let copy = dir.0.join("copy");
            a.export_backup(&copy).unwrap();
            let (seed, sleep) = (seed(&a), std::time::Duration::from_millis(1100));
            let early = back(&dir, "early", &seed);
            // The order is told by the seconds in the knock.
            std::thread::sleep(sleep);
            let late = back(&dir, "late", &seed);
            for a in [&early, &late] {
                carry(a, &b);
            }
            for a in [&early, &late] {
                carry(&b, a);
            }
            for a in if early_first { [&early, &late] } else { [&late, &early] } {
                carry(a, &b);
            }
            talk(&late, &b);
            b.send_text(1, "кто здесь?").unwrap();
            late.send_text(1, "я").unwrap();
            talk(&late, &b);
            assert_eq!(texts(&late).last().unwrap(), "кто здесь?", "{early_first}");
            assert_eq!(texts(&b).last().unwrap(), "я", "{early_first}");
        }
    }

    #[test]
    fn an_earlier_return_that_comes_late_changes_nothing() {
        let (dir, a, b) = friends("late-return");
        let copy = dir.0.join("copy");
        a.export_backup(&copy).unwrap();
        let seed = seed(&a);
        let early = back(&dir, "early", &seed);
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let late = back(&dir, "late", &seed);
        talk(&late, &b);
        // Only now do strangers bring what the first phone said.
        for _ in 0..2 {
            carry(&early, &b);
            carry(&b, &early);
        }
        b.send_text(1, "кто здесь?").unwrap();
        late.send_text(1, "я").unwrap();
        talk(&late, &b);
        assert_eq!(texts(&late).last().unwrap(), "кто здесь?");
        assert_eq!(texts(&b).last().unwrap(), "я");
    }

    #[test]
    fn groups_go_on() {
        let (dir, all) = people("backup-group", 2);
        let [a, b] = &all[..] else { panic!() };
        let (_, link) = a.invite("Борис").unwrap();
        b.join(&link, "Анна").unwrap();
        talk(a, b);
        let g = a.create_group("Поход", "Анна").unwrap();
        a.invite_to_group(g, 1).unwrap();
        talk(a, b);
        let theirs = b.groups().unwrap()[0].id;
        b.join_group(theirs, "Борис").unwrap();
        talk(a, b);
        // Neither a letter nor a list that nobody has taken yet goes out from the copy by itself: whoever was removed since
        // then would get it.
        let blob = a.new_file().unwrap();
        a.write_file(blob, 0, &[7; 100_000]).unwrap();
        let (kind, name) = (crate::model::Kind::File, "план".into());
        a.send_file(g, None, crate::model::Attached { kind, blob, name, once: false }).unwrap();
        let given = |c: &Client| {
            let all = c.db.scan::<Upload>(&m::uploads()).unwrap();
            all.first().map(|(_, u)| crate::attachments::serve(c, u.id, 0).is_some())
        };
        assert_eq!(given(a), Some(true));
        a.send_text(g, "ещё до копии").unwrap();
        a.set_timer(g, 7200).unwrap();
        a.export_backup(&dir.0.join("copy")).unwrap();
        let epoch = |c: &Client, id| c.db.get::<Group>(&m::group(id)).unwrap().unwrap().epoch;
        let before = epoch(b, theirs);
        let letter = a.messages(g, 9).unwrap().into_iter().rfind(|m| m.body.is_letter()).unwrap();
        a.remove_message(g, letter.seq).unwrap();
        a.set_timer(g, 3600).unwrap();
        a.set_timer(g, 0).unwrap();
        talk(a, b);
        assert!(epoch(b, theirs) > before);
        let own = seed(a);
        let heard = |c: &Client, id| {
            let text = |m: &Message| !m.outgoing && matches!(m.body, Body::Text(_));
            c.messages(id, 9).unwrap().into_iter().rfind(text).map(|m| m.body)
        };
        let (now, a) = (epoch(b, theirs), back(&dir, "again", &own));
        assert_eq!(given(&a), Some(false), "nor does a file go to whoever was removed");
        let group: Group = a.db.get(&m::group(g)).unwrap().unwrap();
        a.db.write::<_, DbError>(|t| t.put(&m::group(g), &"damaged")).unwrap();
        assert_eq!(given(&a), Some(false), "nor while nobody knows");
        a.db.write::<_, DbError>(|t| t.put(&m::group(g), &group)).unwrap();
        talk(&a, b);
        assert!(a.groups().unwrap()[0].unsure);
        assert_eq!(b.timer(theirs).unwrap(), 0);
        assert!(a.groups().unwrap()[0].members.iter().all(|m| m.me || m.contact == Some(1)));
        assert_eq!(a.send_text(g, "рано"), Err(ClientError::Unsure));
        assert_eq!(epoch(b, theirs), now, "whoever was removed after the copy would be back");
        assert_eq!(heard(b, theirs), None);
        let given_up = back(&dir, "given-up", &own);
        given_up.leave_group(g).unwrap();
        assert!(!given_up.groups().unwrap()[0].unsure, "nobody is left to get the list");
        a.confirm_group(g).unwrap();
        talk(&a, b);
        assert_eq!(epoch(b, theirs), epoch(&a, g));
        talk(&a, b);
        assert_eq!(heard(b, theirs), Some(Body::Text("ещё до копии".into())));
        a.send_text(g, "идём дальше").unwrap();
        b.send_text(theirs, "идём").unwrap();
        talk(&a, b);
        assert_eq!(heard(b, theirs), Some(Body::Text("идём дальше".into())));
        assert_eq!(heard(&a, g), Some(Body::Text("идём".into())));

        b.export_backup(&dir.0.join("copy")).unwrap();
        let b = back(&dir, "member", &seed(b));
        a.send_text(g, "все тут?").unwrap();
        talk(&a, &b);
        assert_eq!(heard(&b, theirs), Some(Body::Text("все тут?".into())));
    }
}
