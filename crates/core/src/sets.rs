//! §9.9: sets of stickers that people have made and pass on to each other. `msgr-pack` knows their form; here they are sent, kept
//! on this device and taken from a letter or a file. Single stickers of others are kept here as well.

use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};

use msgr_net::crypto::{Digest, h384};
use msgr_pack::{Player, Set, Shape, check};
use serde::{Deserialize, Serialize};

use crate::client::{Client, ClientError, Result};
use crate::db::{DbError, Tx};
use crate::files::{self, Blob};
use crate::media::read_most;
use crate::model::{self as m, Attached, Body, Kind, Spot};

/// So many sets are kept, and so many single stickers.
const MAX_SETS: usize = 64;
const MAX_MINE: usize = 256;

/// A whole set: from a letter, from a file or one of those that are kept.
pub struct Pack {
    pub set: Set,
    /// The name with a part of the hash: nobody else's set can be called so.
    pub full: String,
    hash: Digest,
    raw: Vec<u8>,
    /// A bit for each sticker whose every frame has been decoded: it takes a while, so once is enough.
    proved: AtomicU32,
}

/// Where a file is kept: all of its kind and the one with a number.
type Place = (fn() -> Vec<u8>, fn(u64) -> Vec<u8>, usize);
const SETS: Place = (m::sets, m::set, MAX_SETS);
const MINE: Place = (m::mine, m::my, MAX_MINE);

/// A set that is kept here.
pub struct Kept {
    pub id: u64,
    pub set: Set,
    pub full: String,
}

#[derive(Serialize, Deserialize)]
struct Record {
    hash: Digest,
    blob: u64,
}

impl Pack {
    /// Checks everything but the pixels. `name` is what the file was called, if it was a file.
    pub fn open(raw: Vec<u8>, name: Option<&str>) -> Result<Self> {
        let set = Set::read(&raw).ok_or(ClientError::BadSet)?;
        let hash = h384(&[&raw]);
        if name.is_some_and(|name| !msgr_pack::fits(name, &hash[..])) {
            return Err(ClientError::BadSet);
        }
        let full = msgr_pack::full_name(&set.name, &hash[..]);
        Ok(Self { full, set, hash, raw, proved: AtomicU32::new(0) })
    }

    /// The file of the device at `path`.
    pub fn at(path: &Path) -> Result<Self> {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        // What is heavier than any set is not one.
        let raw = read_most(path, msgr_pack::MOST).map_err(|e| match e {
            ClientError::TooLarge => ClientError::BadSet,
            other => other,
        })?;
        Self::open(raw, Some(&name))
    }

    /// One of its stickers, decoded to the last frame.
    pub fn sticker(&self, number: usize) -> Option<Player> {
        let picture = self.raw.get(self.set.place(number)?)?;
        let bit = 1 << number;
        let known = self.proved.load(Ordering::Relaxed) & bit != 0;
        let player = Player::open(picture.to_vec(), check(picture)?, known)?;
        self.proved.fetch_or(bit, Ordering::Relaxed);
        Some(player)
    }

    /// Decodes every frame of every sticker: takes a while. Nothing of a set with one damaged sticker is added or sent.
    pub fn check(&self) -> Result<()> {
        let whole = (0..self.set.stickers.len()).all(|n| self.sticker(n).is_some());
        whole.then_some(()).ok_or(ClientError::BadSet)
    }

    /// For a file: the whole of it and how it is called.
    pub fn file(&self) -> (String, &[u8]) {
        (format!("{}.{}", self.full, msgr_pack::EXTENSION), &self.raw)
    }

    fn kind(&self) -> Kind {
        Kind::Set { count: self.set.stickers.len() as u16 }
    }
}

impl Client {
    /// Whether the whole file `blob` is what its letter says. Photos and videos are not looked into.
    pub(crate) fn sound(&self, blob: u64, kind: Kind, name: &str) -> Result<bool> {
        match kind {
            Kind::Sticker { width, height, ms } => {
                self.is_sticker(blob, Shape { width, height, ms })
            }
            Kind::Set { count } => {
                let size = self.db.get::<Blob>(&m::blob(blob))?.map_or(0, |b| b.size);
                // Not even read if it is of another size.
                let set = match msgr_pack::possible_size(count, size) {
                    true => Set::read(&self.read_file(blob, 0, size)?),
                    false => None,
                };
                Ok(set.is_some_and(|s| s.name == name && s.stickers.len() == usize::from(count)))
            }
            // Opened, a one-time place is destroyed at once: too late to find out that it is none.
            Kind::Spot => Ok(Spot::decode(&self.read_part(blob, 0, u32::MAX, |_| true)?).is_ok()),
            _ => Ok(true),
        }
    }

    /// Sends a set, in answer to the letter `to` if there is one.
    pub fn send_set(&self, chat: u32, to: Option<u64>, pack: &Pack) -> Result<()> {
        pack.check()?;
        let blob = self.store(&pack.raw)?;
        let (kind, name) = (pack.kind(), pack.set.name.clone());
        let sent = self.send_file(chat, to, Attached { kind, blob, name, once: false });
        if sent.is_err() {
            self.drop_file(blob)?;
        }
        sent
    }

    /// The set in a letter, to be looked at and added. Decodes every frame of it the first time: takes a while.
    pub fn set_in(&self, chat: u32, seq: u64) -> Result<Pack> {
        let msg = self.letters(chat, [seq])?.pop().ok_or(ClientError::NotFound)?;
        let Body::Media { kind: Kind::Set { .. }, blob, ready: true, .. } = msg.body else {
            return Err(ClientError::NotFound);
        };
        let pack = Pack::open(self.media(blob)?.ok_or(ClientError::NotFound)?, None)?;
        if !self.live().proved.contains(&blob) {
            if pack.check().is_err() {
                self.spoiled(chat, seq, blob)?;
                return Err(ClientError::BadSet);
            }
            self.live().proved.insert(blob);
        }
        Ok(pack)
    }

    /// Adds a set to those that are kept, and tells its number. The same one is not added twice. Decodes every frame of it: takes a
    /// while.
    pub fn add_set(&self, pack: &Pack) -> Result<u64> {
        self.add(SETS, (&pack.raw, pack.hash), pack.kind(), || pack.check())
    }

    /// Adds the sticker of a letter to the person's own ones, and tells its number. The same one is not added twice.
    pub fn add_sticker(&self, chat: u32, seq: u64) -> Result<u64> {
        // Decodes it to the last frame, if that has not been done yet.
        self.sticker(chat, seq)?;
        let (raw, shape) = self.sticker_file(chat, seq)?;
        self.add(MINE, (&raw, h384(&[&raw])), shape.into(), || Ok(()))
    }

    /// Whether the sticker of a letter is among the person's own ones. One that the disk has spoiled is not: it may be added again.
    pub fn has_sticker(&self, chat: u32, seq: u64) -> Result<bool> {
        let hash = h384(&[&self.sticker_file(chat, seq)?.0]);
        let mut all = self.db.scan::<Record>(&m::mine())?.into_iter();
        all.find(|(_, record)| record.hash == hash).map_or(Ok(false), |(_, r)| self.readable(&r))
    }

    /// Whether the disk has not spoiled it.
    fn readable(&self, record: &Record) -> Result<bool> {
        match self.media(record.blob) {
            Ok(raw) => Ok(raw.is_some()),
            Err(ClientError::Db(DbError::Damaged)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// The number under which this set is kept here. One that the disk has spoiled is not: it may be added again.
    pub fn number_of(&self, pack: &Pack) -> Result<Option<u64>> {
        let mut all = self.db.scan::<Record>(&m::sets())?.into_iter();
        let Some((key, record)) = all.find(|(_, r)| r.hash == pack.hash) else { return Ok(None) };
        Ok(self.readable(&record)?.then_some(m::seq_of(&key)))
    }

    /// The person's own stickers, the first added first. Those that the disk has lost are not among them.
    pub fn my_stickers(&self) -> Result<Vec<u64>> {
        let mut here = Vec::new();
        for (key, record) in self.db.scan::<Record>(&m::mine())? {
            if self.db.has(&m::blob(record.blob))? {
                here.push(m::seq_of(&key));
            }
        }
        Ok(here)
    }

    /// One of them. Every frame of it was decoded before it was added.
    pub fn my_sticker(&self, id: u64) -> Result<Player> {
        let (raw, shape) = self.my_file(id)?;
        Player::open(raw, shape, true).ok_or(DbError::Damaged.into())
    }

    /// Sends it like any other sticker.
    pub fn send_my_sticker(&self, chat: u32, to: Option<u64>, id: u64) -> Result<()> {
        let (raw, shape) = self.my_file(id)?;
        self.answer_media(chat, to, raw, shape.into(), false)
    }

    pub fn remove_my_sticker(&self, id: u64) -> Result<()> {
        self.remove(m::my(id))
    }

    fn my_file(&self, id: u64) -> Result<(Vec<u8>, Shape)> {
        let record: Record = self.db.get(&m::my(id))?.ok_or(ClientError::NotFound)?;
        let raw = self.media(record.blob)?.ok_or(DbError::Damaged)?;
        let shape = check(&raw).ok_or(DbError::Damaged)?;
        Ok((raw, shape))
    }

    /// Keeps a copy of a file that is `good`: the letter with it may go.
    fn add(
        &self,
        (all, one, most): Place,
        (raw, hash): (&[u8], Digest),
        kind: Kind,
        good: impl FnOnce() -> Result<()>,
    ) -> Result<u64> {
        let same = |t: &Tx<'_>| {
            // Those that the disk has lost are seen nowhere and take nobody's place.
            let (mut here, mut lost) = (0, None);
            for (key, record) in t.scan::<Record>(&all())? {
                match (t.has(&m::blob(record.blob))?, record.hash == hash) {
                    (true, true) => return Ok(Some((key, record))),
                    (true, false) => here += 1,
                    (false, true) => lost = Some((key, record)),
                    (false, false) => {}
                }
            }
            if here >= most { Err(ClientError::TooMany) } else { Ok(lost) }
        };
        // One that the disk has spoiled gives way to the same one from elsewhere, and only when that lies here.
        let spoiled = match self.db.write(|t| same(t))? {
            Some((key, record)) if self.readable(&record)? => return Ok(m::seq_of(&key)),
            before => before.map(|(_, record)| record.blob),
        };
        good()?;
        let blob = self.store(raw)?;
        let added = self.hashed(blob, kind).and_then(|whole| {
            self.db.write(|t| {
                let id = match same(t)? {
                    Some((key, record)) if Some(record.blob) != spoiled => {
                        files::drop_blob(t, blob)?;
                        return Ok(m::seq_of(&key));
                    }
                    Some((key, record)) => {
                        files::drop_blob(t, record.blob)?;
                        m::seq_of(&key)
                    }
                    None => t.next(m::COUNTER)?,
                };
                // It is to stay: the key may lie with the file.
                let key = Some(files::key(t, blob)?);
                t.put(&m::blob(blob), &Blob { loose: false, key, ..whole })?;
                t.gone.push(blob);
                t.put(&one(id), &Record { hash, blob })?;
                Ok(id)
            })
        });
        if added.is_err() {
            self.drop_file(blob)?;
        }
        added
    }

    /// The sets that are kept here, the first added first.
    pub fn sets(&self) -> Result<Vec<Kept>> {
        let all = self.db.scan::<Record>(&m::sets())?;
        let open = |(key, record): (Vec<u8>, Record)| {
            let head = self.read_file(record.blob, 0, msgr_pack::HEAD as u32)?;
            let set = Set::table(&head).ok_or(DbError::Damaged)?;
            let full = msgr_pack::full_name(&set.name, &record.hash[..]);
            Ok(Kept { id: m::seq_of(&key), set, full })
        };
        // One that the disk has spoiled does not take the others with it.
        let spoiled = |kept: &Result<Kept>| {
            matches!(kept, Err(ClientError::NotFound | ClientError::Db(DbError::Damaged)))
        };
        all.into_iter().map(open).filter(|kept| !spoiled(kept)).collect()
    }

    /// A whole set that is kept here, to be passed on or saved.
    pub fn set(&self, id: u64) -> Result<Pack> {
        Pack::open(self.media(self.set_file(id)?)?.ok_or(DbError::Damaged)?, None)
    }

    pub fn remove_set(&self, id: u64) -> Result<()> {
        self.remove(m::set(id))
    }

    fn remove(&self, key: Vec<u8>) -> Result<()> {
        self.db.write(|t| {
            let record: Record = t.get(&key)?.ok_or(ClientError::NotFound)?;
            files::drop_blob(t, record.blob)?;
            Ok(t.del(&key)?)
        })
    }

    /// A sticker of a set that is kept here. Every frame of it was decoded before it was added.
    pub fn set_sticker(&self, id: u64, number: usize) -> Result<Player> {
        let (raw, shape) = self.picture(id, number)?;
        Player::open(raw, shape, true).ok_or(DbError::Damaged.into())
    }

    /// Sends it like any other sticker: the letter does not say from which set it is.
    pub fn send_set_sticker(
        &self,
        chat: u32,
        to: Option<u64>,
        id: u64,
        number: usize,
    ) -> Result<()> {
        let (raw, shape) = self.picture(id, number)?;
        self.answer_media(chat, to, raw, shape.into(), false)
    }

    fn picture(&self, id: u64, number: usize) -> Result<(Vec<u8>, Shape)> {
        let blob = self.set_file(id)?;
        let set = Set::table(&self.read_file(blob, 0, msgr_pack::HEAD as u32)?);
        let place = set.ok_or(DbError::Damaged)?.place(number).ok_or(ClientError::NotFound)?;
        let raw = self.read_file(blob, place.start as u32, place.len() as u32)?;
        let shape = check(&raw).ok_or(DbError::Damaged)?;
        Ok((raw, shape))
    }

    fn set_file(&self, id: u64) -> Result<u64> {
        Ok(self.db.get::<Record>(&m::set(id))?.ok_or(ClientError::NotFound)?.blob)
    }

    /// A loose file with these bytes.
    fn store(&self, raw: &[u8]) -> Result<u64> {
        let blob = self.new_file()?;
        if let Err(e) = self.write_file(blob, 0, raw) {
            self.drop_file(blob)?;
            return Err(e);
        }
        Ok(blob)
    }
}

#[cfg(test)]
mod tests;
