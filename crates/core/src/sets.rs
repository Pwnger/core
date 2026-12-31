//! §9.9: sets of stickers that people have made and pass on to each other. `msgr-pack` knows their form; here they are sent, kept
//! on this device and taken from a letter or a file.

use std::path::Path;

use msgr_net::crypto::{Digest, h384};
use msgr_pack::{Player, Set, Shape, check};
use serde::{Deserialize, Serialize};

use crate::client::{Client, ClientError, Result};
use crate::db::{DbError, Tx};
use crate::files::{self, Blob};
use crate::media::read_most;
use crate::model::{self as m, Attached, Body, Kind, Message};

/// So many sets are kept.
const MAX_SETS: usize = 64;

/// A whole set: from a letter, from a file or one of those that are kept.
pub struct Pack {
    pub set: Set,
    /// The name with a part of the hash: nobody else's set can be called so.
    pub full: String,
    hash: Digest,
    raw: Vec<u8>,
}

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
        Ok(Self { full: msgr_pack::full_name(&set.name, &hash[..]), set, hash, raw })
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
        Player::open(picture.to_vec(), check(picture)?, false)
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
    /// Whether the whole file `blob` is what its letter says. Only stickers and sets are looked into.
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
            _ => Ok(true),
        }
    }

    /// Sends a set, in answer to the letter `to` if there is one.
    pub fn send_set(&self, chat: u32, to: Option<u64>, pack: &Pack) -> Result<()> {
        let blob = self.store(&pack.raw)?;
        let (kind, name) = (pack.kind(), pack.set.name.clone());
        let sent = self.send_file(chat, to, Attached { kind, blob, name, once: false });
        if sent.is_err() {
            self.drop_file(blob)?;
        }
        sent
    }

    /// The set in a letter, to be looked at and added.
    pub fn set_in(&self, chat: u32, seq: u64) -> Result<Pack> {
        self.shown(chat)?;
        let msg = self.db.get::<Message>(&m::message(chat, seq))?.ok_or(ClientError::NotFound)?;
        let Body::Media { kind: Kind::Set { .. }, blob, ready: true, .. } = msg.body else {
            return Err(ClientError::NotFound);
        };
        Pack::open(self.media(blob)?.ok_or(ClientError::NotFound)?, None)
    }

    /// Adds a set to those that are kept, and tells its number. The same one is not added twice. Decodes every frame of it: takes a
    /// while.
    pub fn add_set(&self, pack: &Pack) -> Result<u64> {
        let known = |t: &Tx<'_>| match find(t, &pack.hash)? {
            Some(id) => Ok(Some(id)),
            None if t.keys(&m::sets())?.len() >= MAX_SETS => Err(ClientError::TooMany),
            None => Ok(None),
        };
        if let Some(id) = self.db.write(|t| known(t))? {
            return Ok(id);
        }
        if (0..pack.set.stickers.len()).any(|n| pack.sticker(n).is_none()) {
            return Err(ClientError::BadSet);
        }
        let blob = self.store(&pack.raw)?;
        let added = self.hashed(blob, pack.kind()).and_then(|whole| {
            self.db.write(|t| {
                if let Some(id) = known(t)? {
                    files::drop_blob(t, blob)?;
                    return Ok(id);
                }
                // It is to stay: the key may lie with the file.
                let key = Some(files::key(t, blob)?);
                t.put(&m::blob(blob), &Blob { loose: false, key, ..whole })?;
                t.gone.push(blob);
                let id = t.next(m::COUNTER)?;
                t.put(&m::set(id), &Record { hash: pack.hash, blob })?;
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
        all.into_iter().map(open).collect()
    }

    /// A whole set that is kept here, to be passed on or saved.
    pub fn set(&self, id: u64) -> Result<Pack> {
        Pack::open(self.media(self.set_file(id)?)?.ok_or(DbError::Damaged)?, None)
    }

    pub fn remove_set(&self, id: u64) -> Result<()> {
        self.db.write(|t| {
            let record: Record = t.get(&m::set(id))?.ok_or(ClientError::NotFound)?;
            files::drop_blob(t, record.blob)?;
            Ok(t.del(&m::set(id))?)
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

fn find(t: &Tx<'_>, hash: &Digest) -> Result<Option<u64>> {
    let all = t.scan::<Record>(&m::sets())?;
    Ok(all.into_iter().find(|(_, record)| record.hash == *hash).map(|(key, _)| m::seq_of(&key)))
}

#[cfg(test)]
mod tests;
