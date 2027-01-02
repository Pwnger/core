//! §10.1: files inside the database. A file is a header and pieces of raw bytes, so nothing here ever
//! needs the whole of it in memory: neither sending, nor receiving, nor recording.

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use msgr_net::crypto::{Digest, Hasher, Key, random};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::attachments::{self, PLAIN};
use crate::client::{Client, ClientError, Event, Result, now_ms};
use crate::db::{DbError, Tx, private};
use crate::keyring::{Keyring, sync_folder};
use crate::model::{
    self as m, Attached, Body, Download, Draft, Fading, Kind, Message, MessageStatus, Outgoing,
    Spot,
};
use crate::sets::Pack;
use crate::{cards, outbox, tongues};

/// Seven chunks: with its nonce, tag and key a piece fits a 128 KiB page of the database. Eight would
/// be a few bytes too long and take twice the room.
pub const PIECE: usize = 7 * PLAIN;
pub const MAX_FILE: usize = 256 << 20;
/// Pictures and voice are opened whole. The same size is the most that others carry for us.
pub const SMALL: usize = 2 << 20;

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Blob {
    pub size: u32,
    /// Known once the file is whole: from then on it never changes.
    pub hash: Option<Digest>,
    /// Belongs to no letter and no draft, or is a one-time file being looked at. Such files do not
    /// survive a restart.
    pub loose: bool,
    /// Grows with every write, so that a hash is never put on bytes it was not taken from.
    pub changes: u32,
    /// `None`: the key is in the keyring. The file is not sent yet, or it must vanish.
    pub key: Option<Key>,
    /// The number of the one-time letter that holds the file.
    pub once: Option<u64>,
}

impl Blob {
    fn key(&self, keys: &Keyring, blob: u64) -> Result<Key> {
        self.key.clone().or_else(|| keys.get(blob)).ok_or(ClientError::NotFound)
    }
}

/// A new file. If it may have to vanish, its key goes apart from the database.
pub(crate) fn create(t: &mut Tx<'_>, blob: u64, mut header: Blob, apart: bool) -> Result<()> {
    let key = Zeroizing::new(random()?);
    if apart {
        t.keys.add(blob, key)?;
    } else {
        header.key = Some(key);
    }
    Ok(t.put(&m::blob(blob), &header)?)
}

/// The key of a file that is already in the database.
pub(crate) fn key(t: &Tx<'_>, blob: u64) -> Result<Key> {
    t.get::<Blob>(&m::blob(blob))?.ok_or(ClientError::NotFound)?.key(t.keys, blob)
}

pub(crate) fn most(kind: Kind) -> usize {
    match kind {
        Kind::Photo { .. } | Kind::Voice { .. } => SMALL,
        Kind::Video { .. } | Kind::Circle { .. } | Kind::File => MAX_FILE,
        Kind::Spot => 12,
        Kind::Sticker { .. } => 256 << 10,
        Kind::Set { .. } => msgr_pack::MOST,
    }
}

/// What reaches this many people within five minutes through Tor: more is allowed, but worth a warning.
/// The numbers are from `docs/calc/files.py`.
pub fn advised(people: usize) -> u32 {
    u32::try_from(220_000 * 300 / people.max(1)).unwrap_or(u32::MAX).min(MAX_FILE as u32)
}

/// Bytes of a file's name. Encrypted home folders take 143, and on Windows many programs open nothing whose whole path is
/// longer than 260 signs: a name must leave room for the folders.
pub(crate) const NAME: usize = 120;

type Raw = std::result::Result<Option<Zeroizing<Vec<u8>>>, DbError>;

/// Up to `len` bytes from `at`: less at the end of the file.
fn read(piece: impl Fn(u16) -> Raw, size: u32, at: usize, len: usize) -> Result<Vec<u8>> {
    let end = at.saturating_add(len).min(size as usize);
    let mut out = Vec::with_capacity(end.saturating_sub(at));
    let mut at = at;
    while at < end {
        let index = u16::try_from(at / PIECE).map_err(|_| ClientError::TooLarge)?;
        let piece = piece(index)?.ok_or(DbError::Damaged)?;
        let from = at % PIECE;
        let part = piece.get(from..piece.len().min(from + end - at)).unwrap_or_default();
        if part.is_empty() {
            return Err(DbError::Damaged.into());
        }
        out.extend_from_slice(part);
        at += part.len();
    }
    Ok(out)
}

/// Writes over what is there and past the end, but leaves no holes.
pub(crate) fn write(t: &mut Tx<'_>, blob: u64, at: usize, mut data: &[u8]) -> Result<()> {
    let mut header = t.get::<Blob>(&m::blob(blob))?.ok_or(ClientError::NotFound)?;
    // A video that is being written reserves a fifth more than it needs; what is sent is checked later.
    let end = at.checked_add(data.len()).filter(|end| *end <= MAX_FILE / 4 * 5);
    let end = end.ok_or(ClientError::TooLarge)?;
    if header.hash.is_some() || at > header.size as usize {
        return Err(ClientError::BadInput);
    }
    let (mut at, file) = (at, header.key(t.keys, blob)?);
    while !data.is_empty() {
        let key = m::piece(blob, u16::try_from(at / PIECE).map_err(|_| ClientError::TooLarge)?);
        let from = at % PIECE;
        let (now, later) = data.split_at(data.len().min(PIECE - from));
        let mut piece = t.raw(&file, &key)?.unwrap_or_default();
        if piece.len() < from {
            return Err(DbError::Damaged.into());
        }
        let kept = piece.len().max(from + now.len());
        piece.resize(kept, 0);
        piece.iter_mut().skip(from).zip(now).for_each(|(old, new)| *old = *new);
        t.put_raw(&file, &key, &piece)?;
        (at, data) = (at + now.len(), later);
    }
    header.changes = header.changes.wrapping_add(1);
    header.size = header.size.max(u32::try_from(end).map_err(|_| ClientError::TooLarge)?);
    Ok(t.put(&m::blob(blob), &header)?)
}

/// Drops everything after byte `size`.
pub(crate) fn cut(t: &mut Tx<'_>, blob: u64, size: u32) -> Result<()> {
    let mut header = t.get::<Blob>(&m::blob(blob))?.ok_or(ClientError::NotFound)?;
    if header.hash.is_some() || size > header.size {
        return Err(ClientError::BadInput);
    }
    let (file, piece) = (header.key(t.keys, blob)?, PIECE as u32);
    for index in size.div_ceil(piece)..header.size.div_ceil(piece) {
        t.del(&m::piece(blob, index as u16))?;
    }
    if !size.is_multiple_of(piece) {
        let last = m::piece(blob, (size / piece) as u16);
        let mut data = t.raw(&file, &last)?.ok_or(DbError::Damaged)?;
        data.truncate((size % piece) as usize);
        t.put_raw(&file, &last, &data)?;
    }
    header.changes = header.changes.wrapping_add(1);
    header.size = size;
    Ok(t.put(&m::blob(blob), &header)?)
}

pub(crate) fn drop_blob(t: &mut Tx<'_>, blob: u64) -> std::result::Result<(), DbError> {
    let header = t.get::<Blob>(&m::blob(blob));
    if matches!(header, Err(DbError::Damaged)) {
        // It does not say any more how many pieces there are.
        for key in t.keys(&m::pieces(blob))? {
            t.del(&key)?;
        }
        t.gone.push(blob);
        return t.del(&m::blob(blob));
    }
    if let Some(header) = header? {
        for index in 0..header.size.div_ceil(PIECE as u32) {
            t.del(&m::piece(blob, index as u16))?;
        }
        t.del(&m::blob(blob))?;
        if header.key.is_none() {
            t.gone.push(blob);
        }
    }
    Ok(())
}

/// Drops the files that nobody can open or nobody needs: interrupted imports and recordings, one-time
/// files left open, files whose keys are lost. A backup (`copy`) takes nothing that must be able to
/// vanish.
pub(crate) fn sweep(t: &mut Tx<'_>, copy: bool) -> Result<()> {
    let mut lost = false;
    for key in t.keys(&m::blobs())? {
        let blob = m::seq_of(&key);
        let (loose, gone) = match t.get::<Blob>(&key) {
            Ok(Some(b)) => (b.loose, b.key.is_none() && (copy || t.keys.get(blob).is_none())),
            Ok(None) => continue,
            // The disk has spoiled it, and nobody opens that file any more. It must not keep the person out of all the rest.
            Err(DbError::Damaged) => (false, true),
            Err(e) => return Err(e.into()),
        };
        if loose {
            drop_blob(t, blob)?;
        } else if gone {
            lost = true;
            let coming = t.get::<Download>(&m::download(blob))?;
            attachments::forget(t, blob)?;
            if let Some(d) = coming {
                outbox::set_status(t, d.chat, d.message, |msg| {
                    msg.status = MessageStatus::Failed;
                })?;
            }
        }
    }
    for blob in t.keys.all() {
        // Closed after a letter had taken the file, but before its key left the keyring.
        if t.get::<Blob>(&m::blob(blob))?.is_none_or(|b| b.key.is_some()) {
            t.gone.push(blob);
        }
    }
    if !lost {
        return Ok(());
    }
    for (key, draft) in t.scan::<Draft>(&m::drafts())? {
        if let Some(blob) = draft.blob()
            && !t.has(&m::blob(blob))?
        {
            match draft.text.is_empty() && draft.list.is_none() {
                true => t.del(&key)?,
                false => t.put(&key, &Draft { file: None, ..draft })?,
            }
        }
    }
    for (key, item) in t.scan::<Outgoing>(&m::outbox())? {
        if let Some(upload) = item.upload
            && !t.has(&m::upload(upload))?
        {
            outbox::miss(None, t, &key, &item)?;
        }
    }
    cards::mend(t)?;
    tongues::mend(t)
}

/// A file taken by a letter or a draft. It has one owner, otherwise deleting one letter would take
/// the file from another: only a loose file or one that the draft of this chat already has will do.
pub(crate) fn keep(t: &mut Tx<'_>, blob: u64, draft: &Draft) -> Result<Blob> {
    let mut header = t.get::<Blob>(&m::blob(blob))?.ok_or(ClientError::NotFound)?;
    if header.once.is_some() {
        return Err(ClientError::BadInput);
    }
    if header.loose {
        header.loose = false;
        t.put(&m::blob(blob), &header)?;
    } else if draft.blob() != Some(blob) {
        return Err(ClientError::BadInput);
    }
    Ok(header)
}

/// Names come from other people: no paths, nothing invisible, nothing hidden, no piles of marks over a letter.
pub fn file_name(name: &str) -> String {
    let path =
        |c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c };
    let name: String = crate::content::plain(name, usize::MAX).chars().map(path).collect();
    let edge = |c: char| c.is_whitespace() || c == '.';
    let name = name.trim_matches(edge);
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if ext.len() <= NAME / 2 => (stem, format!(".{ext}")),
        _ => (name, String::new()),
    };
    let cut = |room| {
        let stem = stem.get(..stem.floor_char_boundary(room)).unwrap_or_default();
        // The cut may have come right after a dot.
        if ext.is_empty() { stem.trim_end_matches(edge) } else { stem }
    };
    let room = NAME - ext.len();
    let short = cut(room);
    // On Windows such a name is a device, whatever its ending.
    let first = short.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let port = first.strip_prefix("COM").or_else(|| first.strip_prefix("LPT"));
    let device = matches!(&first[..], "CON" | "PRN" | "AUX" | "NUL")
        || port.is_some_and(|n| n.chars().count() == 1 && n.contains(char::is_numeric));
    match short {
        _ if crate::content::blank(short) => format!("file{ext}"),
        _ if device => format!("_{}{ext}", cut(room - 1)),
        _ => format!("{short}{ext}"),
    }
}

pub(crate) fn disk(e: std::io::Error) -> ClientError {
    match e.kind() {
        std::io::ErrorKind::NotFound => ClientError::NotFound,
        _ => DbError::from(e).into(),
    }
}

/// Only a file: a pipe would never open.
pub(crate) fn open_file(path: &Path) -> Result<File> {
    if !std::fs::metadata(path).map_err(disk)?.is_file() {
        return Err(ClientError::NotFound);
    }
    File::open(path).map_err(disk)
}

impl Client {
    /// Whether this is the database itself or one of its files of keys: nothing else may be written there.
    pub fn is_own(&self, path: &Path) -> bool {
        self.db.is_at(path)
    }

    /// Writes a file outside the database: beside it first, so that whatever has this name stays whole until the
    /// new one is on the disk.
    pub(crate) fn write_out(&self, to: &Path, fill: impl FnOnce(File) -> Result<()>) -> Result<()> {
        if self.db.is_at(to) || to.file_name().is_none() {
            return Err(ClientError::BadInput);
        }
        // Its own short name: a long one with something added might not fit where the name itself does. In sight, because
        // after a power cut a piece of an opened file is left there.
        let draft = to.with_file_name(format!("pwnger-{:08x}.part", u32::from_be_bytes(random()?)));
        let draft = draft.as_path();
        // What has this name already is not ours to delete.
        let file = private().create_new(true).open(draft).map_err(disk)?;
        let made = file.try_clone().map_err(disk).and_then(fill).and_then(|()| {
            file.sync_all().map_err(disk)?;
            std::fs::rename(draft, to).map_err(disk)
        });
        match made {
            // Not every disk can do it, and the file is there anyway.
            Ok(()) => _ = sync_folder(to),
            Err(_) => _ = std::fs::remove_file(draft),
        }
        made
    }

    /// Saves to the device what the program has made of a file itself, a sound in a common format.
    pub fn save_made(&self, data: &[u8], to: &Path) -> Result<()> {
        self.write_out(to, |mut file| file.write_all(data).map_err(disk))
    }

    /// Saves a file from a chat to the device, part by part: it may be bigger than the memory.
    pub fn save_file(&self, blob: u64, to: &Path) -> Result<()> {
        let whole = |b: &Blob| b.hash.is_some() && b.once.is_none();
        let size =
            self.db.get::<Blob>(&m::blob(blob))?.filter(whole).ok_or(ClientError::NotFound)?.size;
        self.write_out(to, |mut file| {
            for at in (0..size).step_by(PIECE) {
                let part = Zeroizing::new(self.read_part(blob, at, PIECE as u32, whole)?);
                file.write_all(&part).map_err(disk)?;
            }
            Ok(())
        })?;
        // Windows asks before it runs what has come from other people, and only this mark tells it. Not every disk keeps it.
        #[cfg(windows)]
        {
            let mut mark = to.as_os_str().to_owned();
            mark.push(":Zone.Identifier");
            let _ = std::fs::write(mark, "[ZoneTransfer]\r\nZoneId=3\r\n");
        }
        Ok(())
    }

    /// An empty file. It lives until the restart unless a letter or a draft takes it.
    pub fn new_file(&self) -> Result<u64> {
        self.db.write(|t| {
            let blob = t.next(m::COUNTER)?;
            create(t, blob, Blob { loose: true, ..Blob::default() }, true)?;
            Ok(blob)
        })
    }

    /// Writes from byte `at`, which may not be past the end. Sent and received files are read only.
    pub fn write_file(&self, blob: u64, at: u32, data: &[u8]) -> Result<()> {
        // A download fills its file itself.
        self.db.write(|t| match t.has(&m::download(blob))? {
            true => Err(ClientError::BadInput),
            false => write(t, blob, at as usize, data),
        })
    }

    /// Copies a file of the device into the database by parts and sends it as it is.
    pub fn send_path(&self, chat: u32, to: Option<u64>, path: &Path) -> Result<()> {
        // A set of stickers goes as what it is, or not at all: as a mere file it could not be added.
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case(msgr_pack::EXTENSION)) {
            return self.send_set(chat, to, &Pack::at(path)?);
        }
        let mut from = open_file(path)?;
        // Before copying hundreds of megabytes.
        let size = from.metadata().map_err(disk)?.len().try_into().unwrap_or(u32::MAX);
        if size as usize > MAX_FILE {
            return Err(ClientError::TooLarge);
        }
        self.db.write(|t| attachments::passes(t, chat, size))?;
        let blob = self.new_file()?;
        let sent = (|| {
            let (mut at, mut part) = (0u32, Vec::new());
            while (&mut from).take(1 << 20).read_to_end(&mut part).map_err(disk)? > 0 {
                self.write_file(blob, at, &part)?;
                // Fits: the limit has just been checked.
                at += part.len() as u32;
                if at as usize > MAX_FILE {
                    return Err(ClientError::TooLarge);
                }
                part.clear();
            }
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            self.send_file(chat, to, Attached { kind: Kind::File, blob, name, once: false })
        })();
        if sent.is_err() {
            self.drop_file(blob)?;
        }
        sent
    }

    /// How many bytes reach everyone in the chat within five minutes. More is allowed.
    pub fn advised(&self, chat: u32) -> Result<u32> {
        let group = self.groups()?.into_iter().find(|g| g.id == chat);
        Ok(advised(group.map_or(1, |g| g.members.iter().filter(|m| !m.me).count())))
    }

    /// Whether a file of this size can go to this chat: asked before the first of several goes.
    pub fn fits(&self, chat: u32, size: u64) -> Result<()> {
        if size == 0 {
            return Err(ClientError::Empty);
        }
        let size = u32::try_from(size).ok().filter(|size| *size as usize <= MAX_FILE);
        let size = size.ok_or(ClientError::TooLarge)?;
        self.db.write(|t| attachments::passes(t, chat, size))
    }

    /// Makes a file that is still being written shorter.
    pub fn cut_file(&self, blob: u64, size: u32) -> Result<()> {
        self.db.write(|t| match t.has(&m::download(blob))? {
            true => Err(ClientError::BadInput),
            false => cut(t, blob, size),
        })
    }

    /// The place in a one-time letter that has been opened.
    pub fn spot(&self, blob: u64) -> Result<Spot> {
        Spot::decode(&self.read_file(blob, 0, u32::MAX)?).map_err(|_| DbError::Damaged.into())
    }

    /// Up to `len` bytes from byte `at`. A one-time file has to be opened first.
    pub fn read_file(&self, blob: u64, at: u32, len: u32) -> Result<Vec<u8>> {
        self.read_part(blob, at, len, |b| b.loose || b.once.is_none())
    }

    pub(crate) fn read_part(
        &self,
        blob: u64,
        at: u32,
        len: u32,
        may: impl Fn(&Blob) -> bool,
    ) -> Result<Vec<u8>> {
        // Before the snapshot: a letter that has just taken the file moves the key into the header.
        let early = self.db.keys.get(blob);
        // One snapshot: the file may be written to or deleted meanwhile.
        self.db.view(|v| {
            let header: Blob = v.get(&m::blob(blob))?.filter(&may).ok_or(ClientError::NotFound)?;
            let key = header.key.or_else(|| early.clone()).ok_or(ClientError::NotFound)?;
            read(|i| v.raw(&key, &m::piece(blob, i)), header.size, at as usize, len as usize)
        })
    }

    /// Opens a one-time file. Its key leaves the disk before anything is shown: from here on only this
    /// process can read the file, and only until `drop_file`.
    pub fn open_once(&self, chat: u32, seq: u64) -> Result<u64> {
        self.open_once_for(chat, seq, || true)
    }

    /// The same for somebody who may close it before our turn comes: `wanted` is asked until the key is gone.
    pub fn open_once_for(&self, chat: u32, seq: u64, wanted: impl Fn() -> bool) -> Result<u64> {
        // The person may leave while we wait for our turn, and even come back: it would vanish without having been seen.
        let veils = self.live().veils;
        let here = || {
            if self.live().veils == veils && wanted() { Ok(()) } else { Err(ClientError::NotFound) }
        };
        let _one = self.db.keys.opening.lock();
        let opened = self.db.write(|t| {
            here()?;
            self.shown(chat)?;
            let msg = t.get::<Message>(&m::message(chat, seq))?.filter(|msg| !msg.outgoing);
            // The screen may still show what vanished while the device slept.
            let fading: Option<Fading> = t.get(&m::fading(chat, seq))?;
            let msg = msg.filter(|msg| !fading.is_some_and(|f| f.over(msg, now_ms())));
            let Some(Body::Media { once: true, ready: true, blob, .. }) = msg.map(|m| m.body)
            else {
                return Err(ClientError::NotFound);
            };
            let sealed = t.get::<Blob>(&m::blob(blob))?.filter(|b| !b.loose);
            let header = Blob { loose: true, ..sealed.ok_or(ClientError::NotFound)? };
            t.put(&m::blob(blob), &header)?;
            t.open_file(blob)?;
            here()?;
            Ok(blob)
        });
        self.emit(Event::Messages(chat));
        opened
    }

    pub fn file_size(&self, blob: u64) -> Result<u32> {
        Ok(self.db.get::<Blob>(&m::blob(blob))?.ok_or(ClientError::NotFound)?.size)
    }

    /// Deletes a file that nobody has taken.
    pub fn drop_file(&self, blob: u64) -> Result<()> {
        // First of all: the disk may refuse the rest.
        self.db.keys.shut(blob);
        self.db.write(|t| {
            if t.get::<Blob>(&m::blob(blob))?.is_some_and(|b| b.loose) {
                drop_blob(t, blob)?;
            }
            Ok(())
        })
    }

    /// Hash of the first `size` bytes, read piece by piece.
    pub(crate) fn hash_file(&self, blob: u64, size: u32) -> Result<Digest> {
        let mut hash = Hasher::default();
        for at in (0..size).step_by(PIECE) {
            hash.update(&Zeroizing::new(self.read_part(blob, at, PIECE as u32, |_| true)?));
        }
        Ok(hash.finish())
    }

    /// The file with the hash of all it holds now. Outside a transaction: hashing a big file takes a
    /// second, and letters must not wait for it.
    pub(crate) fn hashed(&self, blob: u64, kind: Kind) -> Result<Blob> {
        let header: Blob = self.db.get(&m::blob(blob))?.ok_or(ClientError::NotFound)?;
        if header.size == 0 {
            return Err(ClientError::Empty);
        }
        if header.size as usize > most(kind) {
            return Err(ClientError::TooLarge);
        }
        let hash = match header.hash {
            Some(hash) => hash,
            None => self.hash_file(blob, header.size)?,
        };
        Ok(Blob { hash: Some(hash), ..header })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

    use super::*;
    use crate::attachments;
    use crate::model::{Body, Download, Draft, Message, MessageStatus, Upload};
    use crate::testkit::{carry, friends};

    fn bytes(size: usize) -> Vec<u8> {
        (0..size).map(|i| (i * 31 % 251) as u8).collect()
    }

    fn last(c: &Client) -> Message {
        c.messages(1, 1).unwrap().pop().unwrap()
    }

    fn film(c: &Client, data: &[u8]) -> Attached {
        let blob = c.new_file().unwrap();
        c.write_file(blob, 0, data).unwrap();
        let kind = Kind::Video { width: 4, height: 3, ms: 9 };
        Attached { kind, blob, name: String::new(), once: false }
    }

    /// Hands over chunk `i` the way the network does it.
    fn give(from: &Client, to: &Client, i: u16) -> bool {
        let (_, u) = from.db.scan::<Upload>(&m::uploads()).unwrap().pop().unwrap();
        let (_, d) = to.db.scan::<Download>(&m::downloads()).unwrap().pop().unwrap();
        let chunk = attachments::serve(from, u.id, i).unwrap();
        attachments::take(to, d.blob, i, &chunk).unwrap()
    }

    #[test]
    fn files_are_written_and_read_in_any_parts() {
        let (_dir, a, _) = friends("files");
        let whole = bytes(2 * PIECE + 100);
        let blob = a.new_file().unwrap();
        for (i, part) in whole.chunks(50_000).enumerate() {
            a.write_file(blob, (i * 50_000) as u32, part).unwrap();
        }
        assert_eq!(a.file_size(blob).unwrap() as usize, whole.len());
        for (at, len) in [(0, whole.len()), (PIECE - 5, 10), (2 * PIECE, 1000), (whole.len(), 9)] {
            let end = whole.len().min(at + len);
            assert_eq!(a.read_file(blob, at as u32, len as u32).unwrap(), whole[at..end]);
        }
        // The head of a film is written last, over what is already there.
        a.write_file(blob, PIECE as u32 - 2, &[1, 2, 3, 4]).unwrap();
        assert_eq!(a.read_file(blob, PIECE as u32 - 3, 6).unwrap()[1..5], [1, 2, 3, 4]);
        assert_eq!(a.file_size(blob).unwrap() as usize, whole.len());
        assert!(a.write_file(blob, whole.len() as u32 + 1, &[1]).is_err(), "a hole");
        assert_eq!(a.write_file(blob, u32::MAX, &[1]).err(), Some(ClientError::TooLarge));
        assert_eq!(a.advised(1).unwrap(), advised(1));
        // The tail of a recording goes away, inside a piece and exactly between two.
        let tail = a.new_file().unwrap();
        a.write_file(tail, 0, &vec![5; 3 * PIECE]).unwrap();
        assert!(a.cut_file(tail, 3 * PIECE as u32 + 1).is_err());
        for size in [PIECE as u32 + 7, PIECE as u32, 9, 0] {
            a.cut_file(tail, size).unwrap();
            assert_eq!(a.file_size(tail).unwrap(), size);
            assert_eq!(a.read_file(tail, 0, u32::MAX).unwrap(), vec![5; size as usize]);
        }
        a.write_file(tail, 0, &vec![6; PIECE + 1]).unwrap();
        assert_eq!(a.read_file(tail, 0, u32::MAX).unwrap(), vec![6; PIECE + 1]);
        a.drop_file(tail).unwrap();
        a.drop_file(blob).unwrap();
        assert!(a.db.write(|t| t.keys(&m::piece(blob, 0)[..9])).unwrap().is_empty());
    }

    /// Names have limits of their own on every system, and the path to them another.
    #[test]
    fn long_names_and_paths_are_told_apart_from_a_broken_disk() {
        let (dir, a, b) = friends("names");
        let long = |end: &str| dir.0.join(format!("{}{end}", "я".repeat((255 - end.len()) / 2)));
        let from = long("a.pdf");
        std::fs::write(&from, [7; 9]).unwrap();
        a.send_path(1, None, &from).unwrap();
        carry(&a, &b);
        let Body::Media { blob, name, .. } = last(&b).body else { panic!() };
        assert!(name.len() <= NAME && name.ends_with("я.pdf") && name == file_name(&name));
        // The longest name there can be is written as well, and nothing else stays beside it.
        let to = long("b.pdf");
        b.save_file(blob, &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), [7; 9]);
        let parts = std::fs::read_dir(&dir.0).unwrap().flatten();
        assert!(!parts.into_iter().any(|e| e.file_name().to_string_lossy().ends_with(".part")));
        let too_long = Some(ClientError::Db(DbError::LongName));
        // Linux counts bytes, the others count letters. The path itself may be long on Windows: there it is only not found.
        let deep = dir.0.join("folder/".repeat(700));
        for to in
            [dir.0.join("я".repeat(256)), deep].into_iter().take(2 - usize::from(cfg!(windows)))
        {
            assert_eq!(b.save_file(blob, &to).err(), too_long);
            assert_eq!(a.send_path(1, None, &to).err(), too_long);
        }
        assert_eq!(b.save_file(blob, &dir.0.join("none/x")).err(), Some(ClientError::NotFound));
        for (kind, told) in [
            (std::io::ErrorKind::StorageFull, DbError::Full),
            (std::io::ErrorKind::QuotaExceeded, DbError::Full),
            (std::io::ErrorKind::PermissionDenied, DbError::Denied),
            (std::io::ErrorKind::ReadOnlyFilesystem, DbError::Denied),
            (std::io::ErrorKind::TimedOut, DbError::Io),
        ] {
            assert_eq!(DbError::from(std::io::Error::from(kind)), told);
        }
    }

    #[test]
    fn a_piece_fits_its_page() {
        // Page 128 KiB: 12 bytes of its own, the key, the nonce and the tag.
        let room = 128 << 10;
        assert!(PIECE + 12 + 16 + m::piece(1, 1).len() + 12 <= room && PIECE > room * 4 / 5);
        // Nothing of a file that is too big is copied first.
        let huge = std::env::temp_dir().join(format!("msgr-huge-{}", std::process::id()));
        File::create(&huge).unwrap().set_len(MAX_FILE as u64 + 1).unwrap();
        let (_dir, a, _b) = crate::testkit::friends("huge");
        assert_eq!(a.send_path(1, None, &huge).err(), Some(ClientError::TooLarge));
        std::fs::remove_file(&huge).unwrap();
        assert!(MAX_FILE.div_ceil(attachments::PLAIN) <= usize::from(u16::MAX));
    }

    #[test]
    fn a_big_file_comes_when_asked_and_goes_on_from_the_same_place() {
        let (_dir, a, b) = friends("bigfile");
        let whole = bytes(17 << 20);
        a.send_file(1, None, film(&a, &whole)).unwrap();
        carry(&a, &b);
        let n = attachments::count(whole.len() as u32);
        assert!(
            last(&b).held && last(&b).progress == Some((0, n.into())),
            "neighbours don't carry it"
        );
        b.hold_file(1, last(&b).seq, false).unwrap();
        assert!(!last(&b).held);
        // Out of order, twice, and with a chunk of somebody else.
        for i in [9, 3, 8, 3, 0] {
            assert!(give(&a, &b, i));
        }
        assert!(!attachments::take(&b, last(&b).seq, 1, &[0; 16_384]).unwrap());
        assert_eq!(last(&b).progress, Some((4, n.into())));
        assert_eq!(last(&a).progress, Some((9, n.into())), "he asks in order");
        assert_eq!(b.media(last(&b).seq).unwrap(), None);
        for i in 0..n {
            give(&a, &b, i);
        }
        let Body::Media { blob, ready: true, size, .. } = last(&b).body else {
            panic!("not whole")
        };
        assert_eq!((size as usize, b.media(blob).unwrap()), (whole.len(), Some(whole)));
        assert!(b.db.write(|t| t.keys(&m::chunk(blob, 0)[..1])).unwrap().is_empty());
        assert!(b.write_file(blob, 0, &[1]).is_err(), "a letter never changes");
        assert!(b.cut_file(blob, 0).is_err(), "a letter never changes");
        carry(&b, &a);
        assert_eq!((last(&a).status, last(&a).progress), (MessageStatus::Delivered, None));
    }

    #[test]
    fn a_file_is_taken_back_or_refused() {
        let (_dir, a, b) = friends("enough");
        for taken_back in [true, false] {
            a.send_file(1, None, film(&a, &bytes(3 << 20))).unwrap();
            carry(&a, &b);
            give(&a, &b, 0);
            let (who, other) = if taken_back { (&a, &b) } else { (&b, &a) };
            let seq = last(who).seq;
            who.remove_message(1, seq).unwrap();
            assert!(who.messages(1, 9).unwrap().iter().all(|m| m.seq != seq));
            assert!(
                who.db.scan::<Blob>(&m::blobs()).unwrap().iter().all(|(k, _)| m::seq_of(k) != seq)
            );
            carry(who, other);
            let status = if taken_back { MessageStatus::Cancelled } else { MessageStatus::Failed };
            assert_eq!(last(other).status, status);
            assert!(a.db.scan::<Upload>(&m::uploads()).unwrap().is_empty());
            assert!(b.db.scan::<Download>(&m::downloads()).unwrap().is_empty());
        }
        // What has arrived stays with him.
        a.send_text(1, "останется").unwrap();
        carry(&a, &b);
        carry(&b, &a);
        a.remove_message(1, last(&a).seq).unwrap();
        carry(&a, &b);
        assert_eq!(last(&b).body, Body::Text("останется".into()));
    }

    #[test]
    fn a_recording_waits_in_the_chat_through_a_restart() {
        let (dir, a, _b) = friends("draft");
        let file = film(&a, &bytes(PIECE + 1));
        a.set_draft(1, "и слова").unwrap();
        a.attach(1, Some(file.clone())).unwrap();
        a.write_file(file.blob, PIECE as u32 + 1, &[7]).unwrap();
        let lost = a.new_file().unwrap();
        drop(a);
        let a = Client::open(&dir.0.join("0"), "x", crate::testkit::options(&dir)).unwrap();
        assert!(a.file_size(lost).is_err(), "nobody took it");
        let draft = Draft { text: "и слова".into(), file: Some(file.clone()), list: None };
        assert_eq!(a.draft(1).unwrap(), draft);
        assert_eq!(a.file_size(file.blob).unwrap() as usize, PIECE + 2);
        // Cut shorter: the whole one is no longer needed.
        let new = film(&a, &[9; 9]);
        a.attach(1, Some(new.clone())).unwrap();
        assert!(a.file_size(file.blob).is_err());
        a.send_file(1, None, new.clone()).unwrap();
        assert_eq!(a.draft(1).unwrap(), Draft { text: "и слова".into(), ..Draft::default() });
        assert_eq!(a.media(new.blob).unwrap(), Some(vec![9; 9]));
        a.attach(1, Some(film(&a, &[1]))).unwrap();
        a.remove_contact(1).unwrap();
        assert!(a.db.scan::<Blob>(&m::blobs()).unwrap().is_empty());
        assert_eq!(a.attach(1, Some(film(&a, &[1]))).err(), Some(ClientError::NotFound));
    }

    fn once(c: &Client, data: &[u8]) -> Attached {
        Attached { once: true, ..film(c, data) }
    }

    fn deliver(from: &Client, to: &Client) {
        carry(from, to);
        to.hold_file(1, last(to).seq, false).unwrap();
        for i in 0..attachments::count(last(to).body_size()) {
            give(from, to, i);
        }
        carry(to, from);
    }

    impl Message {
        fn body_size(&self) -> u32 {
            let Body::Media { size, .. } = self.body else { panic!("not a file") };
            size
        }
    }

    #[test]
    fn a_one_time_file_is_seen_once() {
        let (dir, a, b) = friends("once");
        let whole = bytes(SMALL + 9);
        let sent = once(&a, &whole);
        a.send_file(1, None, sent.clone()).unwrap();
        assert!(a.read_file(sent.blob, 0, 9).is_err(), "not for the sender either");
        assert!(!last(&a).spent && a.open_once(1, last(&a).seq).is_err());
        carry(&a, &b);
        assert!(b.open_once(1, last(&b).seq).is_err(), "not here yet");
        deliver(&a, &b);
        assert_eq!((last(&a).status, last(&a).spent), (MessageStatus::Delivered, true));
        assert!(a.db.scan::<Blob>(&m::blobs()).unwrap().is_empty() && a.db.keys.all().is_empty());

        let seq = last(&b).seq;
        assert!(!last(&b).spent && b.read_file(seq, 0, 9).is_err() && b.media(seq).is_err());
        // The chat hides or the page is closed while the opening waits for another writer: nobody would see the file.
        b.hide(1, "тихий омут").unwrap();
        b.reveal("тихий омут").unwrap();
        for (hides, back) in [(true, false), (true, true), (false, false)] {
            let page = AtomicBool::new(true);
            let ((busy, begun), (go, wait)) =
                (std::sync::mpsc::channel(), std::sync::mpsc::channel());
            std::thread::scope(|s| {
                let b = &b;
                s.spawn(move || {
                    let hold = |_: &mut Tx<'_>| {
                        busy.send(()).unwrap();
                        wait.recv().unwrap();
                        Ok(())
                    };
                    b.db.write::<(), DbError>(hold).unwrap();
                });
                begun.recv().unwrap();
                let open = s.spawn(|| b.open_once_for(1, seq, || page.load(SeqCst)));
                std::thread::sleep(std::time::Duration::from_millis(200));
                if hides {
                    b.conceal();
                } else {
                    page.store(false, SeqCst);
                }
                // Even if it is there again by then: the page that wanted the file is not.
                assert!(!back || b.reveal("тихий омут").unwrap());
                go.send(()).unwrap();
                assert_eq!(open.join().unwrap(), Err(ClientError::NotFound));
            });
            b.reveal("тихий омут").unwrap();
        }
        b.unhide(1).unwrap();
        // The disk refuses: nothing was seen, and the key is there for the next time, even after a restart.
        b.db.full.store(true, SeqCst);
        assert_eq!(b.open_once(1, seq), Err(ClientError::Db(DbError::Full)));
        b.db.full.store(false, SeqCst);
        let kept = crate::keyring::Keyring::load(&dir.0.join("1"), b.db.key()).unwrap().all();
        assert!(!last(&b).spent && kept == b.db.keys.all() && kept.len() == 1);
        let blob = b.open_once(1, seq).unwrap();
        assert!(last(&b).spent && b.open_once(1, seq).is_err(), "only once");
        assert_eq!(b.media(blob).unwrap().unwrap(), whole);
        assert!(b.send_file(1, None, Attached { blob, ..sent.clone() }).is_err(), "nor sent on");
        // Killed while it was on the screen: nothing can open it any more. Windows lets nobody copy an open database.
        if !cfg!(windows) {
            let copy = dir.0.join("copy");
            for (from, to) in std::iter::once(dir.0.join("1"))
                .chain(crate::keyring::beside(&dir.0.join("1")))
                .zip(std::iter::once(copy.clone()).chain(crate::keyring::beside(&copy)))
            {
                std::fs::copy(from, to).unwrap();
            }
            let killed = Client::open(&copy, "x", crate::testkit::options(&dir)).unwrap();
            assert!(killed.read_file(blob, 0, 9).is_err() && last(&killed).spent);
            assert!(killed.db.write(|t| t.keys(&m::piece(blob, 0)[..1])).unwrap().is_empty());
        }

        // The viewing is over at once, even while the disk makes the deletion wait.
        std::thread::scope(|s| {
            let hold = |_: &mut Tx<'_>| {
                s.spawn(|| b.drop_file(blob).unwrap());
                let mut over = false;
                for _ in 0..500 {
                    over = b.read_file(blob, 0, 9).is_err();
                    if over {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                assert!(over, "readable after it was closed");
                Ok(())
            };
            b.db.write::<(), DbError>(hold).unwrap();
        });
        assert!(b.read_file(blob, 0, 9).is_err() && b.db.keys.get(blob).is_none());
        // The confirmation is lost and the letter comes again.
        carry(&a, &b);
        assert!(last(&b).spent && b.db.scan::<Download>(&m::downloads()).unwrap().is_empty());
        let file = Attached { kind: Kind::File, ..once(&a, &[1]) };
        assert_eq!(a.send_file(1, None, file).err(), Some(ClientError::BadInput));
    }

    #[test]
    fn a_place_can_be_seen_once() {
        let (_dir, a, b) = friends("place-once");
        let spot = Spot { lat: -5, lon: 7, accuracy: 9 };
        a.send_spot(1, None, spot, true).unwrap();
        // Small enough to come together with the letter.
        carry(&a, &b);
        let got = last(&b);
        let Body::Media { kind: Kind::Spot, once: true, blob, .. } = got.body else {
            panic!("not a one-time place")
        };
        assert!(b.spot(blob).is_err(), "shown before it was opened");
        assert_eq!(b.spot(b.open_once(1, got.seq).unwrap()).unwrap(), spot);
        b.drop_file(blob).unwrap();
        assert!(b.spot(blob).is_err() && last(&b).spent);
        let loose = a.answer_media(1, None, spot.encode(), Kind::Spot, false);
        assert_eq!(loose, Err(ClientError::BadInput), "any other place is a letter");
        // It is looked at as soon as it has come: opened, it would be gone.
        let nowhere = a.answer_media(1, None, vec![0x7f; 12], Kind::Spot, true);
        assert_eq!(nowhere, Err(ClientError::BadInput));
    }

    #[test]
    fn our_one_time_file_goes_when_nobody_waits_for_it() {
        let (dir, a, b) = friends("once-back");
        a.send_file(1, None, once(&a, &bytes(SMALL + 7))).unwrap();
        carry(&a, &b);
        // A copy takes neither the file nor what a draft has recorded.
        a.attach(1, Some(film(&a, &[8; 50]))).unwrap();
        let copy = dir.0.join("copy");
        a.export_backup(&copy).unwrap();
        let seed = crate::identity::Seed::from_words(&a.words("x").unwrap()).unwrap();
        let options = crate::testkit::options(&dir);
        let new = Client::restore(&dir.0.join("new"), "y", &seed, &copy, options).unwrap();
        assert!(last(&new).spent && last(&new).status == MessageStatus::Failed);
        assert_eq!(new.draft(1).unwrap(), Draft::default());
        assert!(new.db.scan::<Blob>(&m::blobs()).unwrap().is_empty());
        assert_eq!(a.db.keys.all().len(), 2, "all is in its place here");
        // Taken back before he has got it.
        a.remove_message(1, last(&a).seq).unwrap();
        carry(&a, &b);
        assert!(last(&b).status == MessageStatus::Cancelled && b.db.keys.all().is_empty());
        assert_eq!(a.db.keys.all().len(), 1);
        // Too late for him: nobody will ask for it any more.
        a.send_file(1, None, once(&a, &bytes(SMALL + 9))).unwrap();
        a.db.write(|t| {
            for (key, item) in t.scan::<Outgoing>(&m::outbox())? {
                t.put(&key, &Outgoing { created_ms: 0, ..item })?;
            }
            Ok::<_, DbError>(())
        })
        .unwrap();
        outbox::expire(&a).unwrap();
        assert!(last(&a).spent && last(&a).status == MessageStatus::Failed);
        assert_eq!(a.db.keys.all().len(), 1);
    }

    /// Somebody has copied the database without the two small files beside it.
    #[test]
    fn without_the_keys_their_files_are_dropped() {
        let (dir, a, b) = friends("once-lost");
        a.send_file(1, None, film(&a, &bytes(SMALL + 5))).unwrap();
        deliver(&a, &b);
        let list = Some(m::Checklist {
            title: "Купить".into(), points: vec!["молоко".into()]
        });
        b.draft_list(1, list.clone()).unwrap();
        b.attach(1, Some(film(&b, &[6; 50]))).unwrap();
        a.send_file(1, None, once(&a, &bytes(SMALL + 7))).unwrap();
        carry(&a, &b);
        drop(b);
        for file in crate::keyring::beside(&dir.0.join("1")) {
            std::fs::remove_file(file).unwrap();
        }
        let b = Client::open(&dir.0.join("1"), "x", crate::testkit::options(&dir)).unwrap();
        assert_eq!(b.draft(1).unwrap(), Draft { list, ..Draft::default() });
        let all = b.messages(1, 9).unwrap();
        assert_eq!(b.media(all[0].seq).unwrap(), Some(bytes(SMALL + 5)), "ordinary files stay");
        assert_eq!(all[1].status, MessageStatus::Failed);
    }

    #[test]
    fn deleted_files_give_their_room_back() {
        let (dir, a, _) = friends("room");
        a.send_file(1, None, film(&a, &bytes(40 << 20))).unwrap();
        a.send_text(1, "письмо").unwrap();
        let size = || std::fs::metadata(dir.0.join("0")).unwrap().len();
        assert!(size() > 40 << 20);
        a.remove_message(1, a.messages(1, 2).unwrap()[0].seq).unwrap();
        a.db.shrink();
        assert!(size() < 4 << 20, "{}", size());
        assert_eq!(last(&a).body, Body::Text("письмо".into()));
    }

    #[test]
    fn the_more_people_the_smaller_the_advice() {
        assert_eq!([1, 5, 31].map(|n| advised(n) >> 20), [62, 12, 2]);
        assert_eq!(advised(0), advised(1));
    }

    #[test]
    fn names_of_files_are_harmless() {
        for (name, safe) in [
            ("отчёт за год.pdf", "отчёт за год.pdf"),
            ("../../etc/passwd", "_.._etc_passwd"),
            (" .bashrc", "bashrc"),
            ("фото\u{202e}gpj.exe", "фотоgpj.exe"),
            ("a\nb\0.txt", "a b.txt"),
            ("a\u{301}\u{301}\u{301}\u{301}\u{301}.txt", "á\u{301}\u{301}.txt"),
            ("...", "file"),
            (".\u{fe0f}", "file"),
            ("\u{fe0f}.txt", "file.txt"),
            ("CON.pdf", "_CON.pdf"),
            ("aux", "_aux"),
            ("COM¹.txt", "_COM¹.txt"),
            ("console.txt", "console.txt"),
        ] {
            assert_eq!(file_name(name), safe);
            assert_eq!(file_name(safe), safe);
        }
        let long = file_name(&format!("{}.docx", "ы".repeat(300)));
        assert!(long.len() <= NAME && long.ends_with("ы.docx"));
        assert_eq!(file_name(&long), long);
        // It becomes a device only when the end is cut off.
        let far = format!("CON{}{}", " .".repeat(NAME / 2), "X".repeat(NAME));
        assert_eq!(file_name(&far), "_CON");
        let device = file_name(&format!("con.{}.pdf", "a".repeat(NAME)));
        assert!(device.len() == NAME && device.starts_with("_con.") && device.ends_with(".pdf"));
        let long = file_name(&format!("{}.{}", "a".repeat(110), "b".repeat(17)));
        assert!(long.len() == NAME && long.ends_with(&format!("a.{}", "b".repeat(17))));
        let cut = file_name(&format!("{}. {}", "a".repeat(NAME - 2), "b".repeat(NAME)));
        assert_eq!(cut, "a".repeat(NAME - 2));
        // A space that is not of ASCII is one too.
        assert_eq!(file_name(&format!("{}\u{a0}b", "a".repeat(NAME - 1))), "a".repeat(NAME - 1));
    }

    #[test]
    fn a_file_has_one_owner_and_one_hash() {
        let (_dir, a, _b) = friends("owner");
        let sent = film(&a, &bytes(PIECE));
        a.send_file(1, None, sent.clone()).unwrap();
        assert_eq!(a.send_file(1, None, sent.clone()).err(), Some(ClientError::BadInput));
        assert_eq!(a.attach(1, Some(sent.clone())).err(), Some(ClientError::BadInput));
        // Same size, other bytes: the hash taken before is of no use.
        let new = film(&a, &[3; 50]);
        let before = a.hashed(new.blob, new.kind).unwrap();
        a.write_file(new.blob, 0, &[4; 50]).unwrap();
        let after = a.hashed(new.blob, new.kind).unwrap();
        assert!(before.changes != after.changes && before.hash != after.hash);
        // A chat that is gone does not freeze the file.
        assert!(a.send_file(77, None, new.clone()).is_err());
        a.write_file(new.blob, 50, &[4]).unwrap();
        a.send_file(1, None, new).unwrap();
        assert_eq!(last(&a).status, MessageStatus::Waiting);
    }

    /// Closed between the last chunk and the check of the whole, and there is no network after that.
    #[tokio::test]
    async fn a_file_that_came_whole_is_checked_without_a_network() {
        let (_dir, a, b) = friends("whole");
        let whole = bytes(3 << 20);
        a.send_file(1, None, film(&a, &whole)).unwrap();
        carry(&a, &b);
        assert!(!give(&a, &b, 1), "nobody has asked for so much");
        b.hold_file(1, last(&b).seq, false).unwrap();
        for i in 1..attachments::count(whole.len() as u32) {
            give(&a, &b, i);
        }
        let (_, u) = a.db.scan::<Upload>(&m::uploads()).unwrap().pop().unwrap();
        let (key, d) = b.db.scan::<Download>(&m::downloads()).unwrap().pop().unwrap();
        let first = attachments::chunk(&a, &u, 0).unwrap();
        let first = attachments::open_chunk(&d, 0, &first).unwrap();
        assert!(b.db.write(|t| attachments::add(t, d.blob, &[(0, first)])).unwrap());
        assert!(attachments::step(&b).await.unwrap());
        assert_eq!(b.media(d.blob).unwrap(), Some(whole));
        assert!(!b.db.has(&key).unwrap());
    }
}
