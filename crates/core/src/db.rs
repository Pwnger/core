//! The local database: redb, every value encrypted, the database key locked by a password.
//! From outside only the number of records, their size to within 256 bytes and the sequence numbers of chats and letters
//! are visible: record keys are not encrypted, and the names of people and letters in them are hidden (`Name`).

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;

use argon2::{Algorithm, Argon2, Block, Params, Version};
use msgr_guard::{Secret, Vault};
use msgr_net::crypto::{Key, expand, fill_random, open, random, same, seal};
use redb::{
    CompactionMode, Database, ReadOnlyTable, ReadableDatabase, ReadableTable, StorageError,
    TableDefinition, TransactionError,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use zeroize::Zeroizing;

use crate::client::ClientError;
use crate::keyring::{self, Keyring};
use crate::model::{self as m, is_piece, is_raw};

const DATA: TableDefinition<'_, &[u8], &[u8]> = TableDefinition::new("data");
/// The number is the record format: a program does not read records of another format and says so plainly.
const WRAP: &[u8] = b"wrap 7";
/// The mark under the password that is given under duress. While there is none, random bytes stand in its place: the file
/// does not tell whether it is set.
const SECOND: &[u8] = b"wrap 5 second";
const SECOND_SIZE: usize = 12 + 1 + 16;
/// The key of this mark, under the database key: without it the mark cannot be updated. The record is always there, `None`
/// without such a password: otherwise its presence would give the password away.
const SECOND_KEY: &[u8] = b"2";
const SCREEN: &[u8] = b"3";
/// The key under the password before this one, while the file may still hold it in the open.
const OLD_WRAP: &[u8] = b"4";
/// Another one with every opening.
const OPENED: &[u8] = b"5";
pub(crate) const LOCKS: [&[u8]; 6] = [WRAP, SECOND, SECOND_KEY, SCREEN, OLD_WRAP, OPENED];
/// So many mistakes in a row, and only the password opens the screen.
const SLIPS: u32 = 5;
const STEP: usize = 256;
/// So much deleted is worth a pause to give it back.
const SLACK: u64 = 32 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DbError {
    WrongPassword,
    /// The duress password was given: the database is gone, a new one is in its place. Time to close everything.
    Erased,
    /// The real password and the duress password would be the same.
    SamePassword,
    /// The file already exists on creation or is absent on opening.
    Missing,
    Exists,
    /// The database is opened by another window.
    Busy,
    Damaged,
    /// The database of another version of the program.
    Version,
    /// The name or the whole path is longer than the system or this disk takes.
    LongName,
    /// No room is left, or no more of it is given to this person.
    Full,
    /// The place cannot be read or written by this person.
    Denied,
    Io,
}

/// What a person can do something about is told apart, the rest is "a disk error".
impl From<std::io::Error> for DbError {
    fn from(e: std::io::Error) -> Self {
        use std::io::ErrorKind as Kind;
        match e.kind() {
            Kind::InvalidFilename => Self::LongName,
            Kind::StorageFull | Kind::QuotaExceeded => Self::Full,
            Kind::PermissionDenied | Kind::ReadOnlyFilesystem => Self::Denied,
            _ => Self::Io,
        }
    }
}

impl std::fmt::Display for DbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        ClientError::Db(*self).fmt(f)
    }
}

impl std::error::Error for DbError {}

macro_rules! io_errors {
    ($($t:ty),*) => { $(impl From<$t> for DbError {
        fn from(e: $t) -> Self {
            use redb::Error::{Corrupted, Io, TableDoesNotExist, TableTypeMismatch};
            match e.into() {
                Io(e) => e.into(),
                Corrupted(_) | TableDoesNotExist(_) | TableTypeMismatch { .. } => Self::Damaged,
                _ => Self::Io,
            }
        }
    })* };
}
io_errors!(redb::TransactionError, redb::TableError, redb::StorageError, redb::CommitError);

impl From<crate::Error> for DbError {
    fn from(_: crate::Error) -> Self {
        Self::Damaged
    }
}

/// A person or a letter in the key of a record. Those keys are not encrypted, and the same letter has
/// the same id on both phones: two locked phones could be matched by it.
#[derive(Clone, Copy)]
pub struct Name(pub(crate) [u8; 16]);

/// The key of names. It comes from the seed: a backup brings the records with their names.
type Names = OnceLock<Vault>;

fn name(
    names: &Names,
    of: &[u8],
    seed: impl FnOnce() -> Result<Option<Key>, DbError>,
) -> Result<Name, DbError> {
    let key = match names.get() {
        Some(key) => key,
        None => {
            let key = expand(&seed()?.ok_or(DbError::Damaged)?[..], &[b"msgr/v1/name"])?;
            names.get_or_init(|| Vault::of(&key))
        }
    };
    Ok(Name(*key.with(|key| expand(key, &[of]))?))
}

pub struct Db {
    path: PathBuf,
    /// Empty while the database could not be opened again after a disk failure.
    db: Mutex<Option<Arc<Database>>>,
    key: Arc<Vault>,
    names: Names,
    /// Passwords are changed one at a time: otherwise a second change would overwrite the first, although both succeeded.
    locks: Mutex<()>,
    fresh: Fresh,
    /// Bytes of deleted files that the disk has not got back yet.
    freed: AtomicU64,
    /// Commits begun and ended.
    commits: [AtomicU64; 2],
    pub(crate) keys: Keyring,
    /// The duress password has put another database under this name.
    erased: AtomicBool,
    /// Which opening this one is: another copy of the program leaves another number. `found`: what was there before.
    opening: [u8; 16],
    found: Option<[u8; 16]>,
    /// Our number is written. On a full disk that waits for the first change that succeeds.
    claimed: AtomicBool,
    /// Another copy has had it while it was closed.
    passed_on: AtomicBool,
    /// The disk refuses everything.
    #[cfg(test)]
    pub(crate) full: AtomicBool,
    /// Mistakes in a row at the covered screen.
    slips: AtomicU32,
    /// The login replaced the previous database with a new one.
    pub(crate) replaced: bool,
}

/// The first records of the database that will replace this one on the duress password. `true`: it must not go online.
pub type Fresh = fn(&mut Tx<'_>, bool) -> Result<(), DbError>;

/// What the password opened. Argon2 is computed once: the two cannot be told apart by the response time.
enum Opened {
    Ours(Vault),
    /// `pin`: it was a PIN and not a password.
    Coerced {
        lock: Lock,
        quiet: bool,
        pin: bool,
    },
}

/// The database salt and the key from the password.
struct Lock {
    salt: [u8; 16],
    key: Vault,
}

impl Lock {
    fn new(password: &str, salt: [u8; 16]) -> Result<Self, DbError> {
        Ok(Self { salt, key: password_key(password, &salt)? })
    }

    /// For a record in the database.
    fn key(&self) -> Key {
        self.key.with(|key| Zeroizing::new(*key))
    }

    fn is(&self, key: Option<&Key>) -> bool {
        key.is_some_and(|key| self.key.with(|own| same(own, &key[..])))
    }

    fn wrap(&self, key: &Vault) -> Result<Vec<u8>, DbError> {
        let nonce = random()?;
        let sealed = self.key.with(|own| key.with(|key| seal(own, nonce, WRAP, key.to_vec())))?;
        Ok([&self.salt[..], &nonce, &sealed].concat())
    }

    /// The database key, if the password is the real one.
    fn unwrap(&self, wrapped: &[u8]) -> Result<Vault, DbError> {
        let (nonce, sealed) =
            wrapped.get(16..).and_then(|b| b.split_first_chunk()).ok_or(DbError::Damaged)?;
        let raw = self
            .key
            .with(|key| open(key, *nonce, WRAP, sealed))
            .map_err(|_| DbError::WrongPassword)?;
        let raw = Zeroizing::new(raw);
        Ok(Vault::of(raw.as_slice().try_into().map_err(|_| DbError::Damaged)?))
    }

    fn unmark(&self, second: &[u8]) -> Option<bool> {
        self.key.with(|key| unmark(key, second))
    }
}

fn unmark(key: &[u8; 32], second: &[u8]) -> Option<bool> {
    let (nonce, sealed) = second.split_first_chunk()?;
    Some(open(key, *nonce, SECOND, sealed).ok()? == [1])
}

fn mark(key: &Key, quiet: bool) -> Result<Vec<u8>, DbError> {
    let nonce = random()?;
    Ok([&nonce[..], &seal(key, nonce, SECOND, vec![quiet.into()])?].concat())
}

fn no_mark() -> Result<Vec<u8>, DbError> {
    Ok(random::<SECOND_SIZE>()?.to_vec())
}

/// What opens the covered screen of a program that is running, besides the password. The database is open all that time, so
/// its key depends on neither.
#[derive(Default, Serialize, Deserialize)]
struct Screen {
    pin: Option<Key>,
    /// Does what the duress password does.
    duress: Option<Key>,
    finger: bool,
}

/// By default redb caches up to 1 GiB, which is more than a phone gives the whole app.
fn builder() -> redb::Builder {
    let mut builder = Database::builder();
    builder.set_cache_size(16 << 20);
    builder
}

/// Argon2id: 64 MiB, 3 passes, one thread (RFC 9106, the second recommended profile).
fn password_key(password: &str, salt: &[u8]) -> Result<Vault, DbError> {
    argon2id(password, salt, 64 * 1024, 3)
}

/// `size` is memory in KiB.
pub(crate) fn argon2id(
    password: &str,
    salt: &[u8],
    size: u32,
    passes: u32,
) -> Result<Vault, DbError> {
    let params = Params::new(size, passes, 1, Some(32)).map_err(|_| DbError::Damaged)?;
    // The library leaves its memory as it is, and the key can be computed from the end of it.
    let mut work = Zeroizing::new(vec![Block::default(); params.block_count()]);
    Vault::new(|out| {
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password_into_with_memory(password.as_bytes(), salt, out, &mut **work)
            .map_err(|_| DbError::Damaged)
    })
}

fn salt(table: &impl ReadableTable<&'static [u8], &'static [u8]>) -> Result<[u8; 16], DbError> {
    let wrapped = table.get(WRAP)?.ok_or(DbError::Version)?;
    wrapped.value().first_chunk().copied().ok_or(DbError::Damaged)
}

fn opening(key: &Vault, db: &Database) -> Result<Option<[u8; 16]>, DbError> {
    let table = db.begin_read()?.open_table(DATA)?;
    let raw = table.get(OPENED)?;
    raw.map(|raw| decode(key, OPENED, raw.value())).transpose()
}

fn try_password(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    password: &str,
) -> Result<Opened, DbError> {
    let lock = Lock::new(password, salt(table)?)?;
    let wrapped = table.get(WRAP)?.ok_or(DbError::Version)?;
    let second = table.get(SECOND)?.ok_or(DbError::Version)?;
    match lock.unwrap(wrapped.value()) {
        Err(DbError::WrongPassword) => lock
            .unmark(second.value())
            .map(|quiet| Opened::Coerced { lock, quiet, pin: false })
            .ok_or(DbError::WrongPassword),
        other => other.map(Opened::Ours),
    }
}

type Data<'a> = redb::Table<'a, &'static [u8], &'static [u8]>;

/// Whether this is the duress password.
fn coerces(table: &Data<'_>, lock: &Lock) -> Result<bool, DbError> {
    Ok(table.get(SECOND)?.is_some_and(|raw| lock.unmark(raw.value()).is_some()))
}

/// Whether this is the password.
fn opens(table: &Data<'_>, lock: &Lock) -> Result<bool, DbError> {
    Ok(lock.unwrap(table.get(WRAP)?.ok_or(DbError::Damaged)?.value()).is_ok())
}

/// The database next to it would take it for its own keys or for its former one, and erase it.
fn reserved(path: &Path) -> bool {
    let (base, draft) = (path.with_extension(""), |base: &Path| base.with_extension(""));
    keyring::named_like_one(path) || is_aside(&base, path) || is_aside(&draft(&base), path)
}

impl Db {
    /// `first` puts the records without which the database is useless: they appear together with the file.
    pub fn create(
        path: &Path,
        password: &str,
        fresh: Fresh,
        first: impl FnOnce(&mut Tx<'_>) -> Result<(), DbError>,
    ) -> Result<Self, DbError> {
        if path.exists() || reserved(path) {
            return Err(DbError::Exists);
        }
        Self::make(path, &Lock::new(password, random()?)?, fresh, first, publish)
    }

    /// The same in the place of the database that is there: it is set aside, and only when the new one is
    /// ready.
    pub fn create_over(
        path: &Path,
        password: &str,
        fresh: Fresh,
        first: impl FnOnce(&mut Tx<'_>) -> Result<(), DbError>,
    ) -> Result<Self, DbError> {
        // Everything lies beside the database itself, not beside a link to it.
        let path = &std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        if reserved(path) {
            return Err(DbError::Exists);
        }
        Self::make(path, &Lock::new(password, random()?)?, fresh, first, |draft, path| {
            // Somebody has it open: they would go on writing into a file that is set aside. Held until it is.
            let held = builder().open(path);
            if matches!(held, Err(redb::DatabaseError::DatabaseAlreadyOpen)) {
                return Err(DbError::Busy);
            }
            let old = set_aside(path)?;
            // shortcut: killed right between the two renames, only `.oldN` is there. Android forbids hard links.
            let named = publish(draft, path);
            if let (Err(_), Some(old)) = (&named, old) {
                bring_back(&old, path);
            }
            named
        })
    }

    /// The database is built beside under a random name and gets its own when ready: a failure in the middle of creation
    /// will not leave a file that can neither be opened nor created again.
    fn make(
        path: &Path,
        lock: &Lock,
        fresh: Fresh,
        first: impl FnOnce(&mut Tx<'_>) -> Result<(), DbError>,
        name_it: impl FnOnce(&Path, &Path) -> Result<(), DbError>,
    ) -> Result<Self, DbError> {
        let mut name = path.file_name().ok_or(DbError::Io)?.to_owned();
        name.push(format!(".{:016x}.new", u64::from_be_bytes(random()?)));
        let draft = path.with_file_name(name);
        let made = Self::build(&draft, lock, fresh, first)
            .and_then(|db| name_it(&draft, path).map(|()| db));
        if made.is_err() {
            let _ = std::fs::remove_file(&draft);
        }
        let db = made?;
        let _ = keyring::sync_folder(path);
        // Left from another database under this name.
        for old in keyring::beside(path) {
            let _ = std::fs::remove_file(old);
        }
        // Left by a creation that was cut off. Not overwritten: cut off between two names, it is this very database.
        for old in put_aside(path).iter().filter(|p| p.extension().is_some_and(|e| e == "new")) {
            let _ = std::fs::remove_file(old);
        }
        let keys = Keyring::new(path, &db.key);
        Ok(Self { path: path.into(), keys, ..db })
    }

    fn build(
        draft: &Path,
        lock: &Lock,
        fresh: Fresh,
        first: impl FnOnce(&mut Tx<'_>) -> Result<(), DbError>,
    ) -> Result<Self, DbError> {
        let key = Arc::new(Vault::new(|out| fill_random(out))?);
        let keys = Keyring::new(draft, &key);
        private().create_new(true).open(draft)?;
        let db = builder().create(draft).map_err(|e| match e {
            redb::DatabaseError::Storage(redb::StorageError::Io(e)) => e.into(),
            _ => DbError::Io,
        })?;
        let tx = db.begin_write()?;
        let opening = random()?;
        {
            let mut table = tx.open_table(DATA)?;
            table.insert(WRAP, &lock.wrap(&key)?[..])?;
            table.insert(SECOND, &no_mark()?[..])?;
            let (freed, keys, names) = (&AtomicU64::new(0), &keys, &Names::new());
            let (gone, opened) = (Vec::new(), Vec::new());
            let (changed, log) = (true, None);
            let mut t = Tx { table, key: &key, names, freed, keys, gone, opened, changed, log };
            t.put(SECOND_KEY, &None::<Key>)?;
            t.put(OPENED, &opening)?;
            first(&mut t)?;
        }
        tx.commit()?;
        let db = Mutex::new(Some(Arc::new(db)));
        let (names, locks, freed) = (Names::new(), Mutex::default(), AtomicU64::new(0));
        let commits = Default::default();
        let path = draft.into();
        let (erased, slips, replaced) = (AtomicBool::new(false), AtomicU32::new(0), false);
        Ok(Self {
            path,
            db,
            key,
            names,
            locks,
            fresh,
            freed,
            commits,
            keys,
            erased,
            opening,
            found: None,
            claimed: AtomicBool::new(true),
            passed_on: AtomicBool::new(false),
            #[cfg(test)]
            full: AtomicBool::new(false),
            slips,
            replaced,
        })
    }

    /// The duress password opens a different database: an empty one, in place of this one.
    pub fn open(path: &Path, password: &str, fresh: Fresh) -> Result<Self, DbError> {
        if !path.try_exists()? {
            return Err(DbError::Missing);
        }
        // The files of keys lie beside the database itself, not beside a link to it.
        let path = &std::fs::canonicalize(path)?;
        let cut = |e: &std::io::Error| {
            matches!(e.kind(), std::io::ErrorKind::InvalidData | std::io::ErrorKind::UnexpectedEof)
        };
        let db = builder().open(path).map_err(|e| match e {
            redb::DatabaseError::DatabaseAlreadyOpen => DbError::Busy,
            redb::DatabaseError::Storage(redb::StorageError::Io(e)) if cut(&e) => DbError::Damaged,
            redb::DatabaseError::Storage(redb::StorageError::Io(e)) => e.into(),
            _ => DbError::Damaged,
        })?;
        let opened = try_password(&db.begin_read()?.open_table(DATA)?, password)?;
        let key = match opened {
            Opened::Ours(key) => Arc::new(key),
            Opened::Coerced { lock, quiet, .. } => {
                return replace(path, Some(Arc::new(db)), &lock, quiet, fresh);
            }
        };
        // Right below it may be closed for a moment.
        let found = opening(&key, &db)?;
        let db = Mutex::new(Some(Arc::new(db)));
        // `set_aside` was interrupted: the keys of one-time files live as long as their copies.
        let alone = |p: &PathBuf| {
            p.extension().is_some_and(|e| e.as_encoded_bytes().starts_with(b"keys"))
                && matches!(p.with_extension("").try_exists(), Ok(false))
        };
        burn(put_aside(path).into_iter().filter(alone));
        // What was freed last time is not counted. With nothing to do this takes a fraction of a second.
        let freed = std::fs::metadata(path).map_or(0, |m| m.len()).into();
        let keys = Keyring::new(path, &key);
        let mut new = Self {
            path: path.into(),
            db,
            key,
            names: Names::new(),
            locks: Mutex::default(),
            fresh,
            freed,
            commits: Default::default(),
            keys,
            erased: AtomicBool::new(false),
            opening: random()?,
            found,
            claimed: AtomicBool::new(false),
            passed_on: AtomicBool::new(false),
            #[cfg(test)]
            full: AtomicBool::new(false),
            slips: AtomicU32::new(0),
            replaced: false,
        };
        // Windows lets nobody touch the file of an open database; elsewhere it stays open, and no other copy gets in between.
        let _ = new.forget_old_passwords(cfg!(windows));
        // Not before: while the database was closed, another copy of the program could add a file. From here on it is ours.
        new.has(WRAP)?;
        new.keys = Keyring::load(path, &new.key)?;
        // A full disk is no reason not to open.
        let _ = new.write::<_, DbError>(|t| {
            // Changed only together with the duress password, it would tell of it to whoever compares two copies of the file.
            t.renew_mark()?;
            t.put(OPENED, &new.opening)
        });
        new.shrink();
        Ok(new)
    }

    /// Gives the space of deleted files back to the disk. Everyone else waits: about a second for each
    /// 300 MB that stay. Someone is reading right now — it is left for the next time.
    pub(crate) fn shrink(&self) {
        if self.freed.load(Ordering::Relaxed) < SLACK {
            return;
        }
        let Ok(mut slot) = self.db.lock() else { return };
        let done =
            slot.as_mut().and_then(Arc::get_mut).map(|db| db.compact(CompactionMode::Balanced));
        if matches!(done, Some(Ok(_))) {
            self.freed.store(0, Ordering::Relaxed);
        }
    }

    /// Starts a transaction, and if the disk failed before that, revives the database first. Whoever has it holds the
    /// database too, and lets go of it last: as long as somebody does, its file is not closed, see `close`.
    fn begin<T>(
        &self,
        start: impl Fn(&Database) -> Result<T, TransactionError>,
    ) -> Result<(Arc<Database>, T), DbError> {
        let once = || {
            let db = self.db.lock().ok().and_then(|db| db.clone()).ok_or(DbError::Io)?;
            let tx = start(&db)?;
            Ok((db, tx))
        };
        once().or_else(|e| match self.revive() {
            true => once(),
            false if self.passed_on.load(Ordering::Relaxed) => Err(DbError::Busy),
            false => Err(e),
        })
    }

    /// The disk is gone until `plug`.
    #[cfg(test)]
    pub(crate) fn unplug(&self) {
        *self.db.lock().unwrap() = None;
        std::fs::rename(&self.path, self.path.with_extension("away")).unwrap();
    }

    #[cfg(test)]
    pub(crate) fn plug(&self) {
        std::fs::rename(self.path.with_extension("away"), &self.path).unwrap();
    }

    /// The duress password has been given: nothing of it is left on the disk, and nothing opens it any more.
    pub fn is_erased(&self) -> bool {
        self.erased.load(Ordering::Relaxed)
    }

    /// After a write failure (space ran out) redb refuses everything until the database is opened again.
    fn revive(&self) -> bool {
        let Ok(mut slot) = self.db.lock() else { return false };
        // Even looking into the other one would lock it, and the person is entering it at this moment.
        if self.erased.load(Ordering::Relaxed) || self.passed_on.load(Ordering::Relaxed) {
            return false;
        }
        let failed = |db: &Arc<Database>| {
            let probe = db.try_begin_write();
            matches!(probe, Err(TransactionError::Storage(StorageError::PreviousIo)))
        };
        // Someone else has already opened it: all that is left is to retry.
        if slot.as_ref().is_some_and(|db| !failed(db)) {
            return true;
        }
        // Somebody is still reading it, for a backup perhaps: the file would not close, and the others can read it too.
        if slot.as_ref().is_some_and(|db| Arc::strong_count(db) > 1) {
            return false;
        }
        // Close first: only one can open the file. If it fails, the next call will try.
        *slot = None;
        // Another database could have turned up under the same name: our key would spoil it.
        let ours = |db: &Database| self.ours(db) == Ok(true);
        let Some(db) = builder().open(&self.path).ok().filter(ours) else { return false };
        // Another copy of the program has used it meanwhile: what we keep in memory is wrong now, and only a new start reads it
        // all again.
        let Ok(now) = opening(&self.key, &db) else { return false };
        if now != Some(self.opening) && (self.claimed.load(Ordering::Relaxed) || now != self.found)
        {
            self.passed_on.store(true, Ordering::Relaxed);
            return false;
        }
        *slot = Some(Arc::new(db));
        true
    }

    fn ours(&self, db: &Database) -> Result<bool, DbError> {
        for entry in db.begin_read()?.open_table(DATA)?.iter()? {
            let (k, v) = entry?;
            // Pieces of files have keys of their own.
            if ![WRAP, SECOND].contains(&k.value()) && !is_raw(k.value()) {
                return Ok(unseal(&*self.key, k.value(), v.value()).is_ok());
            }
        }
        Ok(false)
    }

    fn read<T>(
        &self,
        f: impl Fn(&ReadOnlyTable<&'static [u8], &'static [u8]>) -> Result<T, DbError>,
    ) -> Result<T, DbError> {
        let once = || {
            let (_db, tx) = self.begin(Database::begin_read)?;
            f(&tx.open_table(DATA)?)
        };
        match once() {
            // After a failed write the tables of the one still open may look damaged too.
            Err(DbError::Io | DbError::Damaged) if self.revive() => once(),
            other => other,
        }
    }

    /// The duress password was given: the database is gone, whatever was being asked for at that moment.
    fn ours_or_erase(&self, opened: Opened) -> Result<Vault, DbError> {
        match opened {
            Opened::Ours(key) => Ok(key),
            Opened::Coerced { lock, quiet, pin } => {
                // No write will go through from here on: otherwise redb would bring back what was erased from its memory.
                self.erased.store(true, Ordering::Relaxed);
                let old = self.db.lock().ok().and_then(|mut db| db.take());
                self.keys.close();
                let new = replace(&self.path, old, &lock, quiet, self.fresh)?;
                if pin {
                    // What has just been typed is the PIN there too, or the next question would look different.
                    let _ = new.write::<_, DbError>(|t| {
                        t.put(SCREEN, &Screen { pin: Some(lock.key()), ..Screen::default() })
                    });
                }
                Err(DbError::Erased)
            }
        }
    }

    /// Whether `path` names this very database, a file of its keys or a place where an earlier one is put, even one that is
    /// not there yet. Unsure means yes: writing there would destroy it, or it would be erased together with them.
    pub(crate) fn is_at(&self, path: &Path) -> bool {
        // There are disks that do not tell capitals from small letters. There and back, the last time sign by sign: one Greek
        // letter has two small ones, and one German letter two kinds of capitals.
        let low = |p: &Path| {
            let signs = p.to_string_lossy().to_lowercase().to_uppercase();
            PathBuf::from(signs.chars().flat_map(char::to_lowercase).collect::<String>())
        };
        let Ok(own) = self.path.canonicalize().map(|own| low(&own)) else { return true };
        let named = || Some(folder(path).canonicalize().ok()?.join(path.file_name()?));
        let same = |p: PathBuf| {
            let p = low(&p);
            let aside = || p.parent() == own.parent() && is_aside(&own, &p);
            p == own || keyring::beside(&own).contains(&p) || aside()
        };
        // A link leads to the file, but it is the link that has a name in this folder.
        path.canonicalize().is_ok_and(same) || named().is_some_and(same)
    }

    #[cfg(test)]
    pub(crate) fn key(&self) -> &Arc<Vault> {
        &self.key
    }

    #[cfg(test)]
    #[cfg(target_os = "linux")]
    pub(crate) fn names(&self) -> &Vault {
        self.names.get().unwrap()
    }

    #[cfg(test)]
    #[cfg(target_os = "linux")]
    pub(crate) fn password_key(&self, password: &str) -> Vault {
        password_key(password, &self.read(salt).unwrap()).unwrap()
    }

    pub(crate) fn name(&self, of: &[u8]) -> Result<Name, DbError> {
        name(&self.names, of, || self.get(m::SEED))
    }

    pub fn change_password(&self, old: &str, new: &str) -> Result<(), DbError> {
        let _one = self.locks.lock();
        let key = self.unlock(old)?;
        let (_db, tx) = self.begin(Database::begin_write)?;
        {
            let mut table = tx.open_table(DATA)?;
            // The salt is the old one: the mark also rests on it, and we do not know its password.
            let lock = Lock::new(new, salt(&table)?)?;
            let screen = table.get(SCREEN)?;
            let screen =
                screen.map(|raw| decode::<Screen>(&key, SCREEN, raw.value())).transpose()?;
            if coerces(&table, &lock)? || lock.is(screen.and_then(|s| s.duress).as_ref()) {
                return Err(DbError::SamePassword);
            }
            let old = table.insert(WRAP, &lock.wrap(&key)?[..])?.map(|raw| raw.value().to_vec());
            let old = old.as_deref().and_then(|old| old.get(16..)).ok_or(DbError::Damaged)?;
            // Those that could not be wiped yet wait on.
            let all = table.get(OLD_WRAP)?;
            let all = all.map(|raw| decode::<Vec<Vec<u8>>>(&key, OLD_WRAP, raw.value()));
            let mut all = all.transpose()?.unwrap_or_default();
            all.push(old.to_vec());
            table.insert(OLD_WRAP, &encode(&key, OLD_WRAP, &all)?[..])?;
            table.insert(OPENED, &encode(&key, OPENED, &self.opening)?[..])?;
        }
        tx.commit()?;
        self.claimed.store(true, Ordering::Relaxed);
        // The password has changed, whatever becomes of the wiping: if it fails, the next start does it.
        let _ = self.forget_old_passwords(false);
        Ok(())
    }

    /// Freed pages of the file still hold the key of the database under the old passwords. `alone`: nobody uses the database
    /// yet, and it may be closed for a while.
    fn forget_old_passwords(&self, alone: bool) -> Result<(), DbError> {
        let Some(old) = self.get::<Vec<Vec<u8>>>(OLD_WRAP)? else { return Ok(()) };
        // The commit before the last is there for a crash: it must not lead to a page that is wiped.
        self.write::<_, DbError>(|t| {
            let new = t.table.get(WRAP)?.ok_or(DbError::Damaged)?.value().to_vec();
            t.set(WRAP, &new)
        })?;
        if alone {
            // The next look into it opens it again.
            *self.db.lock().map_err(|_| DbError::Io)? = None;
            wipe(&self.path, &old, true)?;
        } else {
            // While it is open, nobody else writes.
            let (_db, _still) = self.begin(Database::begin_write)?;
            wipe(&self.path, &old, false)?;
        }
        self.forgotten(&old)
    }

    /// While the database was closed, another copy of the program could change the password once more.
    fn forgotten(&self, wiped: &[Vec<u8>]) -> Result<(), DbError> {
        self.write(|t| {
            let mut left: Vec<Vec<u8>> = t.get(OLD_WRAP)?.unwrap_or_default();
            left.retain(|one| !wiped.contains(one));
            if left.is_empty() { t.del(OLD_WRAP) } else { t.put(OLD_WRAP, &left) }
        })
    }

    /// One at a time: two duress passwords at once would each put a new database in place.
    fn unlock(&self, password: &str) -> Result<Vault, DbError> {
        if self.erased.load(Ordering::Relaxed) {
            return Err(DbError::Erased);
        }
        self.ours_or_erase(self.read(|table| try_password(table, password))?)
    }

    pub fn check_password(&self, password: &str) -> Result<(), DbError> {
        let _one = self.locks.lock();
        self.unlock(password).map(|_| ())
    }

    /// The password or, until there have been too many mistakes, a PIN. Under duress both work as they do everywhere: `quiet`
    /// keeps the new database from going online directly.
    pub fn check_screen(&self, typed: &str, quiet: bool) -> Result<(), DbError> {
        let _one = self.locks.lock();
        let mut result = self.unlock(typed).map(|_| ());
        if result == Err(DbError::WrongPassword)
            && self.slips.fetch_add(1, Ordering::Relaxed) < SLIPS
        {
            let screen = self.screen()?;
            let lock = Lock::new(typed, self.read(salt)?)?;
            if lock.is(screen.pin.as_ref()) {
                result = Ok(());
            } else if lock.is(screen.duress.as_ref()) {
                return self.ours_or_erase(Opened::Coerced { lock, quiet, pin: true }).map(|_| ());
            }
        }
        if result.is_ok() {
            self.slips.store(0, Ordering::Relaxed);
        }
        result
    }

    fn screen(&self) -> Result<Screen, DbError> {
        Ok(self.get(SCREEN)?.unwrap_or_default())
    }

    /// The PIN under duress goes with it.
    pub fn set_pin(&self, password: &str, pin: Option<&str>) -> Result<(), DbError> {
        self.change_screen(password, pin, coerces, |screen, pin| {
            if pin.is_none() {
                screen.duress = None;
            }
            screen.pin = pin;
        })
    }

    pub fn set_duress_pin(&self, password: &str, pin: Option<&str>) -> Result<(), DbError> {
        self.change_screen(password, pin, opens, |screen, pin| {
            // A finger is easier to force than a PIN. It can be let again.
            screen.finger &= pin.is_none();
            screen.duress = pin;
        })
    }

    fn change_screen(
        &self,
        password: &str,
        pin: Option<&str>,
        other: fn(&Data<'_>, &Lock) -> Result<bool, DbError>,
        change: impl FnOnce(&mut Screen, Option<Key>),
    ) -> Result<(), DbError> {
        let _one = self.locks.lock();
        self.unlock(password)?;
        self.write(|t| {
            let salt = salt(&t.table)?;
            let lock = pin.map(|pin| Lock::new(pin, salt)).transpose()?;
            // The passwords are tried first, and one of them may be as short as a PIN.
            if lock.as_ref().map_or(Ok(false), |lock| other(&t.table, lock))? {
                return Err(DbError::SamePassword);
            }
            let pin = lock.map(|lock| lock.key());
            let mut screen: Screen = t.get(SCREEN)?.unwrap_or_default();
            change(&mut screen, pin);
            if screen.pin.is_none() && screen.duress.is_some() {
                return Err(DbError::Missing);
            }
            if screen.pin.is_some() && screen.pin == screen.duress {
                return Err(DbError::SamePassword);
            }
            t.put(SCREEN, &screen)
        })
    }

    pub fn has_pin(&self) -> Result<bool, DbError> {
        Ok(self.screen()?.pin.is_some())
    }

    pub fn has_duress_pin(&self) -> Result<bool, DbError> {
        Ok(self.screen()?.duress.is_some())
    }

    /// There is a PIN, and it has not been guessed at too often.
    pub fn takes_pin(&self) -> Result<bool, DbError> {
        Ok(self.slips.load(Ordering::Relaxed) < SLIPS && self.has_pin()?)
    }

    /// To let it the password is needed: a finger of somebody else may be known to the computer.
    pub fn set_finger(&self, password: Option<&str>) -> Result<(), DbError> {
        let _one = self.locks.lock();
        password.map(|password| self.unlock(password)).transpose()?;
        let finger = password.is_some();
        self.write(|t| t.put(SCREEN, &Screen { finger, ..t.get(SCREEN)?.unwrap_or_default() }))
    }

    /// Too many mistakes stop the finger too: only the password helps then.
    pub fn takes_finger(&self) -> Result<bool, DbError> {
        Ok(self.slips.load(Ordering::Relaxed) < SLIPS && self.screen()?.finger)
    }

    /// Sets the duress password or removes it. `quiet`: the new database must not go online.
    pub fn set_second(
        &self,
        password: &str,
        second: Option<&str>,
        quiet: impl FnOnce(&Tx<'_>) -> Result<bool, DbError>,
    ) -> Result<(), DbError> {
        let _one = self.locks.lock();
        self.unlock(password)?;
        self.write(|t| {
            let Some(second) = second else {
                t.set(SECOND, &no_mark()?)?;
                return t.put(SECOND_KEY, &None::<Key>);
            };
            let lock = Lock::new(second, salt(&t.table)?)?;
            let pin = t.get::<Screen>(SCREEN)?.and_then(|screen| screen.pin);
            if opens(&t.table, &lock)? || lock.is(pin.as_ref()) {
                return Err(DbError::SamePassword);
            }
            t.put(SECOND_KEY, &Some(lock.key()))?;
            // As with a PIN under duress.
            if let Some(screen) = t.get::<Screen>(SCREEN)?.filter(|screen| screen.finger) {
                t.put(SCREEN, &Screen { finger: false, ..screen })?;
            }
            let quiet = quiet(t)?;
            t.hush(quiet)
        })
    }

    pub fn has_second(&self) -> Result<bool, DbError> {
        Ok(self.get::<Option<Key>>(SECOND_KEY)?.flatten().is_some())
    }

    /// Everything inside `f` is saved as a whole or not saved at all.
    pub fn write<T, E: From<DbError>>(
        &self,
        f: impl FnOnce(&mut Tx<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
        // To the very end: while it is open, no other copy gets to the keys of the files.
        let (_db, tx) = self.begin(Database::begin_write)?;
        let (out, gone, opened, changed) = {
            let table = tx.open_table(DATA).map_err(DbError::from)?;
            let (key, names, freed, keys) = (&*self.key, &self.names, &self.freed, &self.keys);
            let (gone, opened) = (Vec::new(), Vec::new());
            let (changed, log) = (false, None);
            let mut t = Tx { table, key, names, freed, keys, gone, opened, changed, log };
            let mut out = f(&mut t);
            // Only with something else: a full disk must let those in who only read.
            if out.is_ok() && t.changed && !self.claimed.load(Ordering::Relaxed) {
                out = t.put(OPENED, &self.opening).map_err(E::from).and(out);
            }
            (out, t.gone, t.opened, t.changed)
        };
        let done = out.and_then(|out| {
            // Otherwise dropped: a commit would wait for the disk, and nothing has changed.
            if changed {
                self.commit(tx)?;
            }
            Ok(out)
        });
        match &done {
            // Not before: had the transaction failed, the files would still be needed.
            Ok(_) => self.keys.forget(&gone),
            Err(_) => opened.into_iter().for_each(|file| self.keys.take_back(file)),
        }
        done
    }

    fn commit(&self, tx: redb::WriteTransaction) -> Result<(), DbError> {
        #[cfg(test)]
        if self.full.load(Ordering::Relaxed) {
            return Err(DbError::Full);
        }
        self.commits[0].fetch_add(1, Ordering::SeqCst);
        let done = tx.commit();
        self.commits[1].fetch_add(1, Ordering::SeqCst);
        done?;
        self.claimed.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// The same number twice: nothing has changed in between. `None` — a change is being written right now, and others
    /// may see it before its writer does.
    pub(crate) fn settled(&self) -> Option<u64> {
        let ended = self.commits[1].load(Ordering::SeqCst);
        (self.commits[0].load(Ordering::SeqCst) == ended).then_some(ended)
    }

    pub fn get<T: DeserializeOwned>(&self, key: &[u8]) -> Result<Option<T>, DbError> {
        self.read(|t| t.get(key)?.map(|v| decode(&*self.key, key, v.value())).transpose())
    }

    pub(crate) fn has(&self, key: &[u8]) -> Result<bool, DbError> {
        self.read(|t| Ok(t.get(key)?.is_some()))
    }

    /// Several records as they were at the same moment.
    pub(crate) fn view<T>(
        &self,
        f: impl Fn(&View<'_>) -> Result<T, ClientError>,
    ) -> Result<T, ClientError> {
        // The storage may ask to repeat, so its errors and ours go separate ways.
        self.read(|table| match f(&View { table, key: &self.key }) {
            Err(ClientError::Db(e)) => Err(e),
            other => Ok(other),
        })?
    }

    /// All records whose key starts with `prefix`, in key order.
    pub fn scan<T: DeserializeOwned>(&self, prefix: &[u8]) -> Result<Vec<(Vec<u8>, T)>, DbError> {
        self.read(|t| scan(t, &*self.key, prefix, prefix))
    }

    pub fn keys(&self, prefix: &[u8]) -> Result<Vec<Vec<u8>>, DbError> {
        self.read(|t| keys(t, prefix))
    }

    /// The last `limit` records with this key prefix, in forward order.
    pub fn last<T: DeserializeOwned>(
        &self,
        prefix: &[u8],
        limit: usize,
    ) -> Result<Vec<(Vec<u8>, T)>, DbError> {
        let end = [prefix, &[0xff; 16]].concat();
        self.read(|t| last(t, &*self.key, prefix, &end, limit))
    }

    /// Goes over the records one by one: all of them together may not fit into memory. What belongs to them can be read from
    /// the same moment.
    pub(crate) fn visit<T: DeserializeOwned>(
        &self,
        prefix: &[u8],
        mut f: impl FnMut(&View<'_>, &[u8], T) -> Result<(), DbError>,
    ) -> Result<(), DbError> {
        // After a failed write the tables of the one still open may look damaged, as in `read`.
        self.has(prefix)?;
        let (_db, tx) = self.begin(Database::begin_read)?;
        let table = tx.open_table(DATA)?;
        for entry in table.range(prefix..)? {
            let (k, v) = entry?;
            if !k.value().starts_with(prefix) {
                break;
            }
            let view = View { table: &table, key: &self.key };
            f(&view, k.value(), decode(&*self.key, k.value(), v.value())?)?;
        }
        Ok(())
    }

    /// Goes over all records as they would be after `f`, which is undone at once: others may write meanwhile. Those about
    /// passwords are left out, and pieces of files stay under the keys of their files.
    pub(crate) fn after<E: From<DbError>>(
        &self,
        f: impl FnOnce(&mut Tx<'_>) -> Result<(), E>,
        mut each: impl FnMut(&[u8], &[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut left = None;
        let undone = self.write(|t| {
            t.log = Some(BTreeMap::new());
            f(t)?;
            // What was there before: nobody else can have written since.
            left = Some((self.begin(Database::begin_read)?, t.log.take().unwrap_or_default()));
            Err::<(), E>(DbError::Io.into())
        });
        let Some(((_db, tx), changed)) = left else { return undone };
        let mut hand = |key: &[u8], value: &[u8]| {
            if self.is_erased() {
                return Err(DbError::Erased.into());
            }
            if is_raw(key) {
                return each(key, value);
            }
            if LOCKS.contains(&key) { Ok(()) } else { each(key, &unseal(&*self.key, key, value)?) }
        };
        let table = tx.open_table(DATA).map_err(DbError::from)?;
        for entry in table.iter().map_err(DbError::from)? {
            let (k, v) = entry.map_err(DbError::from)?;
            if !changed.contains_key(k.value()) {
                hand(k.value(), v.value())?;
            }
        }
        changed.iter().try_for_each(|(k, v)| v.as_ref().map_or(Ok(()), |v| hand(k, v)))
    }
}

/// The databases that are being erased in the background.
static ERASING: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());

/// Whether one of them is still there.
pub fn is_erasing() -> bool {
    ERASING.lock().is_ok_and(|all| all.iter().any(|one| !one.is_finished()))
}

/// A program waits here before it ends: until the big file is overwritten, the real password still opens what is left of it.
pub fn finish_erasing() {
    let all = ERASING.lock().map(|mut all| std::mem::take(&mut *all)).unwrap_or_default();
    all.into_iter().for_each(|one| _ = one.join());
}

/// Puts a new, empty database in place of this one and erases the previous ones. The login looks ordinary: the erasing of
/// large files follows. On flash memory copies of pages can survive even that; only the real password protects them.
fn replace(
    path: &Path,
    mut old: Option<Arc<Database>>,
    lock: &Lock,
    quiet: bool,
    fresh: Fresh,
) -> Result<Db, DbError> {
    let aside = put_aside(path);
    // Open before the swap: after it this name belongs to the new database.
    let open = |p: &Path| {
        let file = (!p.is_symlink()).then(|| File::options().read(true).write(true).open(p));
        file?.ok()
    };
    let here = with_keys(path.to_owned());
    let mut files: Vec<_> = aside.iter().cloned().chain(here).filter_map(|p| open(&p)).collect();
    // The small ones first: they hold the keys of one-time files and drafts. The key of the database lies
    // inside the big one, so until that is erased the real password still opens it.
    files.sort_by_key(|file| file.metadata().map_or(0, |m| m.len()));
    let make = || {
        Db::make(
            path,
            lock,
            fresh,
            |t| fresh(t, quiet),
            |draft, path| std::fs::rename(draft, path).map_err(DbError::from),
        )
    };
    let made = make().or_else(|_| {
        // No room even for an empty database: erase first. On Windows an open one can be neither overwritten nor replaced.
        close(&mut old);
        for file in files.drain(..) {
            // Somebody may still hold it open, and then only this gives the space back.
            let _ = file.try_clone().and_then(erase);
            let _ = file.set_len(0);
        }
        let _ = std::fs::remove_file(path);
        make()
    });
    for p in aside {
        let _ = std::fs::remove_file(p);
    }
    let dir = folder(path).to_owned();
    let erasing = std::thread::spawn(move || {
        // The swap must reach the disk before the previous one disappears.
        let _ = File::open(dir).map(|dir| dir.sync_all());
        close(&mut old);
        files.into_iter().for_each(|file| _ = erase(file));
    });
    if let Ok(mut all) = ERASING.lock() {
        all.push(erasing);
    }
    made.map(|db| Db { replaced: true, ..db })
}

/// The last accesses to the previous database are about to end, and it closes after them.
fn close(old: &mut Option<Arc<Database>>) {
    for _ in 0..100 {
        if old.as_ref().is_none_or(|db| Arc::strong_count(db) == 1) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    *old = None;
}

const BLOCK: usize = 4096;

/// What cannot be overwritten does not keep the rest from it, but the caller hears of it.
pub(crate) fn erase(file: File) -> std::io::Result<()> {
    overwrite(file, true)
}

/// `sparse`: leave the holes. After a failed attempt zeros may be only in the memory of the system, so the small files of
/// keys are overwritten whole.
pub(crate) fn overwrite(mut file: File, sparse: bool) -> std::io::Result<()> {
    let size = file.metadata()?.len();
    let (mut block, mut done) = (vec![0; BLOCK], Ok(()));
    for at in (0..size).step_by(BLOCK) {
        block.truncate(usize::try_from(size - at).unwrap_or(BLOCK));
        let mut read = || file.seek(SeekFrom::Start(at)).and_then(|_| file.read_exact(&mut block));
        // Most likely a hole. It needs room on the disk to be written, and there is nothing in it to wipe.
        if sparse && read().is_ok() && block.iter().all(|b| *b == 0) {
            continue;
        }
        block.fill(0);
        let wrote = file.seek(SeekFrom::Start(at)).and_then(|_| file.write_all(&block));
        done = done.and(wrote);
    }
    file.sync_all()?;
    done
}

const OLD: std::ops::RangeInclusive<u32> = 1..=9999;

/// The database that was set aside as `old`. A name in use by any of its three files is not free: an
/// interrupted attempt may have left the files of keys alone.
fn old_name(db: &Path, n: u32) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(format!(".old{n}"));
    name.into()
}

fn with_keys(db: PathBuf) -> impl Iterator<Item = PathBuf> {
    keyring::beside(&db).into_iter().chain([db])
}

/// Without the password nobody can open the database, but the file stays: the password may yet be remembered.
fn set_aside(db: &Path) -> std::io::Result<Option<PathBuf>> {
    if !db.try_exists()? {
        return Ok(None);
    }
    let free = |p: &PathBuf| with_keys(p.clone()).all(|p| matches!(p.try_exists(), Ok(false)));
    let old = OLD.map(|n| old_name(db, n)).find(free);
    let old = old.ok_or(std::io::ErrorKind::AlreadyExists)?;
    shift(db, &old).map(|()| Some(old))
}

/// Moves a database together with its keys.
fn shift(db: &Path, new: &Path) -> std::io::Result<()> {
    // Copies: whenever it is interrupted, the database has its keys beside it, whatever its name is.
    let copy = |from: &Path, to: &Path| {
        // Not known is not absent: the keys would be burnt below.
        if from.try_exists()? {
            let mut new = private().create(true).truncate(true).open(to)?;
            std::io::copy(&mut File::open(from)?, &mut new)?;
            new.sync_all()?;
        }
        Ok(())
    };
    let (keys, copies) = (keyring::beside(db), keyring::beside(new));
    let moved = keys.iter().zip(&copies).try_for_each(|(from, to)| copy(from, to));
    let moved = moved.and_then(|()| std::fs::rename(db, new));
    // The database is under one name only, and so are its keys. Which name, the disk must remember first: after a
    // power cut the database would come back without them.
    if moved.is_err() || keyring::sync_folder(db).is_ok() {
        burn(if moved.is_ok() { keys } else { copies });
    }
    moved
}

/// Overwrites with zeros everything that equals one of these. They are of one length. `closed`: nothing of ours keeps other
/// copies of the program away from the file.
fn wipe(path: &Path, old: &[Vec<u8>], closed: bool) -> Result<(), DbError> {
    const PART: usize = 1 << 20;
    let size = old.first().map_or(0, Vec::len);
    if size == 0 {
        return Ok(());
    }
    let io = |_| DbError::Io;
    let mut file = File::options().read(true).write(true).open(path).map_err(io)?;
    if closed {
        // Otherwise a page could get new records between our look at it and the zeros.
        file.try_lock().map_err(|_| DbError::Busy)?;
    }
    let (mut part, mut at) = (Vec::with_capacity(PART + size), 0);
    loop {
        file.seek(SeekFrom::Start(at)).map_err(io)?;
        part.clear();
        let got = (&mut file).take((PART + size) as u64).read_to_end(&mut part).map_err(io)?;
        let found = |w: &[u8]| old.iter().any(|old| old == w);
        for (i, _) in part.windows(size).enumerate().filter(|(_, w)| found(w)) {
            file.seek(SeekFrom::Start(at + i as u64)).map_err(io)?;
            file.write_all(&vec![0; size]).map_err(io)?;
        }
        if got <= PART {
            return file.sync_all().map_err(io);
        }
        at += PART as u64;
    }
}

fn burn(keys: impl IntoIterator<Item = PathBuf>) {
    for key in keys {
        // Behind a link there is a file of the person, not ours.
        if !key.is_symlink() {
            let _ = File::options().read(true).write(true).open(&key).and_then(erase);
        }
        let _ = std::fs::remove_file(key);
    }
}

/// Erases a database with its keys and everything that was once set aside from it. Nobody may have it open. On flash memory
/// copies of pages can survive even that; only the password protects them.
pub(crate) fn destroy(path: &Path) -> Result<(), DbError> {
    // Held until its own turn comes: nobody can open it while the others are being erased.
    let held = builder().open(path);
    if matches!(held, Err(redb::DatabaseError::DatabaseAlreadyOpen)) {
        return Err(DbError::Busy);
    }
    // Everything lies beside the database itself, not beside a link to it.
    let link = path;
    let path = &std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    // Nothing is erased before all of it has been found: "nothing is left" must be true.
    let aside = find_aside(path).into_iter().collect::<std::io::Result<Vec<_>>>()?;
    let mut files: Vec<_> = aside.into_iter().chain(with_keys(path.to_owned())).collect();
    // The keys first: interrupted after them, it leaves nothing that could be read.
    files.sort_by_key(|p| std::fs::metadata(p).map_or(0, |m| m.len()));
    burn(files.iter().filter(|p| *p != path).cloned());
    drop(held);
    burn([path.clone()]);
    if link.is_symlink() {
        std::fs::remove_file(link)?;
    }
    let _ = File::open(folder(path)).map(|dir| dir.sync_all());
    let gone = files.iter().all(|p| matches!(p.try_exists(), Ok(false)));
    if gone { Ok(()) } else { Err(DbError::Io) }
}

/// The new database has not taken the place: the old one returns to it.
fn bring_back(old: &Path, db: &Path) {
    // Another program has made one of its own here.
    if !matches!(db.try_exists(), Ok(false)) {
        return;
    }
    let _ = shift(old, db);
}

/// The directory of a file. For a name without a directory it is the current one.
pub(crate) fn folder(path: &Path) -> &Path {
    path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

/// Whether the name of `path` is one that we give to an earlier database, to a draft or to the keys of either.
fn is_aside(db: &Path, path: &Path) -> bool {
    let tail = || {
        // Not as text: the name of the database may be none.
        let (name, db) = (path.file_name()?.as_encoded_bytes(), db.file_name()?.as_encoded_bytes());
        let tail = std::str::from_utf8(name.strip_prefix(db)?).ok()?;
        let keys = [".keys0", ".keys1"].into_iter().find_map(|keys| tail.strip_suffix(keys));
        keys.unwrap_or(tail).strip_prefix('.')
    };
    let Some(tail) = tail() else { return false };
    // Only names that are really given: a copy with a date in its name belongs to the person.
    let number = tail.strip_prefix("old").and_then(|n| n.parse::<u32>().ok());
    let old = number.is_some_and(|n| OLD.contains(&n) && tail == format!("old{n}"));
    let draft = tail.strip_suffix(".new").is_some_and(|n| {
        n.len() == 16 && n.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    });
    old || draft
}

/// Everything that `set_aside` put away, even the files of keys that were left alone, and the drafts that a power cut during
/// a creation has left. An error stands for what could not be seen.
fn find_aside(db: &Path) -> Vec<std::io::Result<PathBuf>> {
    let near = match std::fs::read_dir(folder(db)) {
        Ok(near) => near,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => return vec![Err(e)],
    };
    let near = near.map(|entry| entry.map(|entry| entry.path()));
    near.filter(|p| p.as_ref().map_or(true, |p| is_aside(db, p))).collect()
}

/// The same, as far as it can be seen.
fn put_aside(db: &Path) -> Vec<PathBuf> {
    find_aside(db).into_iter().flatten().collect()
}

/// Gives the finished database its name, never replacing a file that already exists.
fn publish(draft: &Path, path: &Path) -> Result<(), DbError> {
    match std::fs::hard_link(draft, path) {
        Ok(()) => {
            let _ = std::fs::remove_file(draft);
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(DbError::Exists),
        // A file system without hard links.
        Err(_) if path.exists() => Err(DbError::Exists),
        Err(_) => std::fs::rename(draft, path).map_err(DbError::from),
    }
}

/// For a file of ours. Nobody else on this computer can open a new one, not even in its first moment.
pub(crate) fn private() -> std::fs::OpenOptions {
    let mut file = File::options();
    file.write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
    file
}

fn scan<T: DeserializeOwned>(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    key: &impl Secret,
    prefix: &[u8],
    from: &[u8],
) -> Result<Vec<(Vec<u8>, T)>, DbError> {
    let mut out = Vec::new();
    for entry in table.range(from..)? {
        let (k, v) = entry?;
        if !k.value().starts_with(prefix) {
            break;
        }
        out.push((k.value().to_vec(), decode(key, k.value(), v.value())?));
    }
    Ok(out)
}

/// The last `limit` records before `end` or at it, in their order.
fn last<T: DeserializeOwned>(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    key: &impl Secret,
    from: &[u8],
    end: &[u8],
    limit: usize,
) -> Result<Vec<(Vec<u8>, T)>, DbError> {
    let mut out = Vec::new();
    for entry in table.range(from..=end)?.rev().take(limit) {
        let (k, v) = entry?;
        out.push((k.value().to_vec(), decode(key, k.value(), v.value())?));
    }
    out.reverse();
    Ok(out)
}

fn keys(
    table: &impl ReadableTable<&'static [u8], &'static [u8]>,
    prefix: &[u8],
) -> Result<Vec<Vec<u8>>, DbError> {
    let mut out = Vec::new();
    for entry in table.range(prefix..)? {
        let key = entry?.0.value().to_vec();
        if !key.starts_with(prefix) {
            break;
        }
        out.push(key);
    }
    Ok(out)
}

pub(crate) fn encode<T: Serialize>(
    key: &impl Secret,
    name: &[u8],
    value: &T,
) -> Result<Vec<u8>, DbError> {
    let nonce = random()?;
    // Spare room in the size, so that buffer growth does not leave unwiped copies in memory.
    let size = postcard::experimental::serialized_size(value).map_err(|_| DbError::Damaged)?;
    let mut plain = Vec::with_capacity((size + 4).next_multiple_of(STEP) + 16);
    plain.extend_from_slice(&u32::try_from(size).map_err(|_| DbError::Damaged)?.to_be_bytes());
    let mut plain = postcard::to_extend(value, plain).map_err(|_| DbError::Damaged)?;
    plain.resize(plain.len().next_multiple_of(STEP), 0);
    // The record name is part of the check: values cannot be swapped.
    Ok([&nonce[..], &key.with(|key| seal(key, nonce, name, plain))?].concat())
}

fn unseal(key: &impl Secret, name: &[u8], raw: &[u8]) -> Result<Zeroizing<Vec<u8>>, DbError> {
    let (nonce, ct) = raw.split_first_chunk().ok_or(DbError::Damaged)?;
    Ok(Zeroizing::new(key.with(|key| open(key, *nonce, name, ct))?))
}

pub(crate) fn decode<T: DeserializeOwned>(
    key: &impl Secret,
    name: &[u8],
    raw: &[u8],
) -> Result<T, DbError> {
    let plain = unseal(key, name, raw)?;
    let (len, rest) = plain.split_first_chunk().ok_or(DbError::Damaged)?;
    let data = rest.get(..u32::from_be_bytes(*len) as usize).ok_or(DbError::Damaged)?;
    postcard::from_bytes(data).map_err(|_| DbError::Damaged)
}

pub(crate) struct View<'a> {
    table: &'a ReadOnlyTable<&'static [u8], &'static [u8]>,
    key: &'a Vault,
}

impl View<'_> {
    pub fn get<T: DeserializeOwned>(&self, key: &[u8]) -> Result<Option<T>, DbError> {
        self.table.get(key)?.map(|v| decode(self.key, key, v.value())).transpose()
    }

    pub fn scan<T: DeserializeOwned>(&self, prefix: &[u8]) -> Result<Vec<(Vec<u8>, T)>, DbError> {
        scan(self.table, self.key, prefix, prefix)
    }

    /// What `keep` makes of the last records, `limit` of those that it has let through, in their order. Nothing before them is
    /// read: thousands may lie there, or a damaged one.
    pub fn latest<T: DeserializeOwned, U>(
        &self,
        prefix: &[u8],
        limit: usize,
        mut keep: impl FnMut(T) -> Result<Option<U>, DbError>,
    ) -> Result<Vec<U>, DbError> {
        let (mut out, end) = (Vec::new(), [prefix, &[0xff; 16]].concat());
        for entry in self.table.range(prefix..=end.as_slice())?.rev() {
            if out.len() == limit {
                break;
            }
            let (k, v) = entry?;
            out.extend(keep(decode(self.key, k.value(), v.value())?)?);
        }
        out.reverse();
        Ok(out)
    }

    /// Bytes put by `Tx::put_raw` under the key of their file.
    pub fn raw(&self, file: &Key, name: &[u8]) -> Result<Option<Zeroizing<Vec<u8>>>, DbError> {
        self.table.get(name)?.map(|v| unseal(file, name, v.value())).transpose()
    }
}

pub struct Tx<'a> {
    table: redb::Table<'a, &'static [u8], &'static [u8]>,
    key: &'a Vault,
    names: &'a Names,
    freed: &'a AtomicU64,
    pub(crate) keys: &'a Keyring,
    /// Files whose keys leave the keyring together with this transaction.
    pub(crate) gone: Vec<u64>,
    /// Files whose keys have left the disk for memory. They go back if the transaction fails.
    opened: Vec<u64>,
    changed: bool,
    /// What has been put and removed, if that is asked for.
    log: Option<BTreeMap<Vec<u8>, Option<Vec<u8>>>>,
}

impl Tx<'_> {
    fn set(&mut self, key: &[u8], value: &[u8]) -> Result<(), DbError> {
        self.changed = true;
        self.table.insert(key, value)?;
        if let Some(log) = &mut self.log {
            log.insert(key.to_vec(), Some(value.to_vec()));
        }
        Ok(())
    }

    /// From here on the key of this file is only in memory.
    pub(crate) fn open_file(&mut self, file: u64) -> Result<(), DbError> {
        self.opened.push(file);
        self.keys.open(file)
    }

    /// The new database must not go online directly if the real one was forbidden to. Without a duress password the bytes
    /// change all the same: two copies of the file must not tell whether there is one.
    pub fn hush(&mut self, quiet: bool) -> Result<(), DbError> {
        let key = self.get::<Option<Key>>(SECOND_KEY)?.flatten();
        self.set(SECOND, &key.map_or_else(no_mark, |key| mark(&key, quiet))?)
    }

    /// The same under a new nonce, or other random bytes if there is no duress password.
    fn renew_mark(&mut self) -> Result<(), DbError> {
        let Some(key) = self.get::<Option<Key>>(SECOND_KEY)?.flatten() else {
            return self.hush(false);
        };
        let quiet = self.table.get(SECOND)?.and_then(|old| unmark(&key, old.value()));
        quiet.map_or(Ok(()), |quiet| self.hush(quiet))
    }

    pub fn put<T: Serialize>(&mut self, key: &[u8], value: &T) -> Result<(), DbError> {
        self.set(key, &encode(self.key, key, value)?)
    }

    pub fn get<T: DeserializeOwned>(&self, key: &[u8]) -> Result<Option<T>, DbError> {
        self.table.get(key)?.map(|v| decode(self.key, key, v.value())).transpose()
    }

    /// Bytes as they are, without length and padding: a piece of a file must fit its page.
    pub(crate) fn put_raw(&mut self, file: &Key, name: &[u8], bytes: &[u8]) -> Result<(), DbError> {
        let nonce = random()?;
        let sealed = [&nonce[..], &seal(file, nonce, name, bytes.to_vec())?].concat();
        self.set(name, &sealed)
    }

    pub(crate) fn raw(
        &self,
        file: &Key,
        name: &[u8],
    ) -> Result<Option<Zeroizing<Vec<u8>>>, DbError> {
        self.table.get(name)?.map(|v| unseal(file, name, v.value())).transpose()
    }

    pub fn has(&self, key: &[u8]) -> Result<bool, DbError> {
        Ok(self.table.get(key)?.is_some())
    }

    /// Returns a record that `Db::after` handed out.
    pub(crate) fn put_plain(&mut self, key: &[u8], plain: Vec<u8>) -> Result<(), DbError> {
        let whole = plain.split_first_chunk().is_some_and(|(len, rest)| {
            plain.len().is_multiple_of(STEP) && u32::from_be_bytes(*len) as usize <= rest.len()
        });
        if is_raw(key) {
            return self.set(key, &plain);
        }
        if LOCKS.contains(&key) || !whole {
            return Err(DbError::Damaged);
        }
        let nonce = random()?;
        self.set(key, &[&nonce[..], &self.key.with(|own| seal(own, nonce, key, plain))?].concat())
    }

    pub fn del(&mut self, key: &[u8]) -> Result<(), DbError> {
        let old = self.table.remove(key)?;
        self.changed |= old.is_some();
        if let Some(log) = &mut self.log {
            log.insert(key.to_vec(), None);
        }
        if let Some(old) = old.filter(|_| is_piece(key)) {
            self.freed.fetch_add(old.value().len() as u64, Ordering::Relaxed);
        }
        Ok(())
    }

    pub(crate) fn name(&self, of: &[u8]) -> Result<Name, DbError> {
        name(self.names, of, || self.get(m::SEED))
    }

    pub fn scan<T: DeserializeOwned>(&self, prefix: &[u8]) -> Result<Vec<(Vec<u8>, T)>, DbError> {
        scan(&self.table, self.key, prefix, prefix)
    }

    /// The last `limit` records with the key `end` or before it.
    pub(crate) fn last<T: DeserializeOwned>(
        &self,
        prefix: &[u8],
        end: &[u8],
        limit: usize,
    ) -> Result<Vec<(Vec<u8>, T)>, DbError> {
        last(&self.table, self.key, prefix, end, limit)
    }

    /// The same, but starting from the key `from`.
    pub fn scan_from<T: DeserializeOwned>(
        &self,
        prefix: &[u8],
        from: &[u8],
    ) -> Result<Vec<(Vec<u8>, T)>, DbError> {
        scan(&self.table, self.key, prefix, from)
    }

    /// Keys with this prefix. Values are not read: postcard cannot skip unknown ones.
    pub fn keys(&self, prefix: &[u8]) -> Result<Vec<Vec<u8>>, DbError> {
        keys(&self.table, prefix)
    }

    /// The first key with this beginning, not before `from`.
    pub fn first(&self, prefix: &[u8], from: &[u8]) -> Result<Option<Vec<u8>>, DbError> {
        let first = self.table.range(from..)?.next().transpose()?;
        Ok(first.map(|(k, _)| k.value().to_vec()).filter(|k| k.starts_with(prefix)))
    }

    /// The next free number of counter `name`.
    pub fn next(&mut self, name: &[u8]) -> Result<u64, DbError> {
        let n = self.get::<u64>(name)?.unwrap_or(0) + 1;
        self.put(name, &n)?;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(name: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("msgr-db-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    /// The disk is full in the middle: no keys of one-time files are left under another name.
    #[test]
    fn a_failed_move_leaves_no_copies() {
        let p = path("aside");
        let keys = keyring::beside(&p);
        std::fs::write(&p, "db").unwrap();
        std::fs::write(&keys[0], "keys").unwrap();
        std::fs::create_dir_all(&keys[1]).unwrap();
        assert!(set_aside(&p).is_err());
        assert!(p.exists() && keys[0].exists() && put_aside(&p).is_empty());
        // Another program was quicker.
        let old = old_name(&p, 1);
        std::fs::write(&old, "old").unwrap();
        bring_back(&old, &p);
        assert_eq!(std::fs::read(&p).unwrap(), b"db");
        for file in [&p, &old, &keys[0]] {
            std::fs::remove_file(file).unwrap();
        }
        std::fs::remove_dir(&keys[1]).unwrap();
    }

    /// The disk failed, and until it was back another copy of the program had the database.
    #[test]
    fn what_another_copy_has_had_is_not_ours_any_more() {
        let p = path("meanwhile");
        let db = Db::create(&p, "pw", none, |t| t.put(b"a0", &7u8)).unwrap();
        db.keys.add(1, Key::new([1; 32])).unwrap();
        db.unplug();
        db.plug();
        assert_eq!(db.get::<u8>(b"a0").unwrap(), Some(7), "nobody else has been there");
        db.unplug();
        db.plug();
        let other = Db::open(&p, "pw", none).unwrap();
        other.keys.add(2, Key::new([2; 32])).unwrap();
        drop(other);
        for _ in 0..2 {
            assert_eq!(db.get::<u8>(b"a0"), Err(DbError::Busy));
            assert_eq!(db.write(|t| t.put(b"a0", &8u8)), Err(DbError::Busy));
        }
        drop(db);
        let db = Db::open(&p, "pw", none).unwrap();
        assert_eq!((db.keys.all(), db.get::<u8>(b"a0")), (vec![1, 2], Ok(Some(7))));
        db.unplug();
        db.plug();
        // The other one could not write its number while it was being opened: it does that with its first change.
        let other = Db::open(&p, "pw", none).unwrap();
        other.write(|t| t.put(OPENED, &db.opening)).unwrap();
        other.claimed.store(false, Ordering::Relaxed);
        other.write(|t| t.put(b"a0", &9u8)).unwrap();
        drop(other);
        assert_eq!(db.get::<u8>(b"a0"), Err(DbError::Busy));
        for file in keyring::beside(&p).iter().chain([&p]) {
            std::fs::remove_file(file).unwrap();
        }
    }

    /// Only the keys that were wiped are forgotten.
    #[test]
    fn a_password_changed_meanwhile_is_wiped_too() {
        let p = path("once-more");
        // Not an array: that one is written without its length.
        let both = Vec::from([vec![1u8], vec![2]]);
        let db = Db::create(&p, "pw", none, |t| t.put(OLD_WRAP, &both)).unwrap();
        db.forgotten(&[vec![1]]).unwrap();
        assert_eq!(db.get::<Vec<Vec<u8>>>(OLD_WRAP).unwrap(), Some(vec![vec![2]]));
        db.forgotten(&[vec![2]]).unwrap();
        assert!(!db.has(OLD_WRAP).unwrap());
        drop(db);
        std::fs::remove_file(&p).unwrap();
    }

    /// Opened by a link to it: the keys lie beside the file itself.
    #[cfg(unix)]
    #[test]
    fn a_link_to_the_database_finds_its_keys() {
        let (path, link) = (path("linked"), path("linked-link"));
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&path, &link).unwrap();
        drop(Db::create(&path, "pw", none, |t| t.put(b"a0", &7u8)).unwrap());
        let db = Db::open(&link, "pw", none).unwrap();
        assert_eq!(db.get::<u8>(b"a0").unwrap(), Some(7));
        assert!(keyring::beside(&link).iter().all(|k| !k.exists()));
    }

    #[test]
    fn encrypted_atomic_and_locked() {
        let p = path("main");
        let secret = "очень-приметная-строка".to_owned();
        {
            let db = Db::create(&p, "пароль", none, |t| t.put(b"a0", &1u8)).unwrap();
            assert_eq!(db.get::<u8>(b"a0").unwrap(), Some(1));
            db.write::<_, DbError>(|t| t.put(b"a1", &secret)).unwrap();
            db.write::<_, DbError>(|t| t.put(b"a2", &7u64)).unwrap();
            let failed = db.write(|t| {
                t.put(b"a2", &8u64)?;
                Err::<(), _>(DbError::Io)
            });
            assert!(failed.is_err());
            assert_eq!(db.get::<u64>(b"a2").unwrap(), Some(7), "rolled back as a whole");
            assert_eq!(Db::open(&p, "пароль", none).err(), Some(DbError::Busy));
            assert_eq!(Db::create(&p, "x", none, |_| Ok(())).err(), Some(DbError::Exists));
        }
        let raw = std::fs::read(&p).unwrap();
        assert!(!raw.windows(10).any(|w| secret.as_bytes().starts_with(w)), "visible on disk");
        assert_eq!(Db::open(&p, "другой", none).err(), Some(DbError::WrongPassword));
        let long = p.with_file_name("д".repeat(300));
        assert_eq!(Db::open(&long, "пароль", none).err(), Some(DbError::LongName));
        for taken in [
            "base.keys1",
            "base.KEYS0",
            "base.old1",
            "base.old2.keys0",
            "base.0123456789abcdef.new",
        ] {
            let taken = p.with_file_name(taken);
            assert_eq!(Db::create(&taken, "x", none, |_| Ok(())).err(), Some(DbError::Exists));
            assert_eq!(Db::create_over(&taken, "x", none, |_| Ok(())).err(), Some(DbError::Exists));
        }
        let empty = p.with_extension("empty");
        drop(Database::create(&empty).unwrap());
        assert_eq!(Db::open(&empty, "пароль", none).err(), Some(DbError::Damaged));
        for left in [0, 100, raw.len() / 2] {
            std::fs::write(&empty, &raw[..left]).unwrap();
            assert_eq!(Db::open(&empty, "пароль", none).err(), Some(DbError::Damaged), "{left}");
        }
        // The key is stored under another name, as another version would: this is not damage.
        let rename = |from: &[u8], to: &[u8]| {
            let tx = Database::open(&p).unwrap();
            let tx = tx.begin_write().unwrap();
            {
                let mut table = tx.open_table(DATA).unwrap();
                let raw = table.remove(from).unwrap().unwrap().value().to_vec();
                table.insert(to, &raw[..]).unwrap();
            }
            tx.commit().unwrap();
        };
        rename(WRAP, b"wrap");
        assert_eq!(Db::open(&p, "пароль", none).err(), Some(DbError::Version));
        rename(b"wrap", WRAP);
        let db = Db::open(&p, "пароль", none).unwrap();
        assert_eq!(db.get::<String>(b"a1").unwrap().unwrap(), secret);
        assert_eq!(db.change_password("нет", "новый").err(), Some(DbError::WrongPassword));
        db.change_password("пароль", "новый").unwrap();
        drop(db);
        assert_eq!(Db::open(&p, "пароль", none).err(), Some(DbError::WrongPassword));
        assert!(Db::open(&p, "новый", none).unwrap().has_record());
        std::fs::remove_file(&p).unwrap();
        assert_eq!(Db::open(&p, "новый", none).err(), Some(DbError::Missing));
    }

    #[test]
    fn old_password_leaves_nothing_in_the_file() {
        let p = path("wiped");
        // Windows lets nobody read the file of an open database, nor wipe it: that is left to the next start.
        let again = |db: Db, password: &str| {
            drop(db);
            if cfg!(windows) {
                drop(Db::open(&p, password, none).unwrap());
            }
        };
        let db = Db::create(&p, "seen by others", none, |t| t.put(b"a", &1u8)).unwrap();
        let old =
            db.read(|t| Ok::<_, DbError>(t.get(WRAP)?.unwrap().value()[16..].to_vec())).unwrap();
        let copies = || {
            let raw = std::fs::read(&p).unwrap();
            raw.windows(old.len()).filter(|w| *w == old).count()
        };
        // So many free pages that the next writes do not fill them all.
        let fill = |db: &Db| {
            for n in 0..50u8 {
                db.write::<_, DbError>(|t| t.put(b"wrap 6", &vec![n; 3000])).unwrap();
            }
        };
        fill(&db);
        for _ in 0..3 {
            db.write::<_, DbError>(|t| {
                let same = t.table.get(WRAP)?.unwrap().value().to_vec();
                t.set(WRAP, &same)
            })
            .unwrap();
        }
        drop(db);
        assert!(copies() > 1, "freed pages keep it");
        let db = Db::open(&p, "seen by others", none).unwrap();
        db.change_password("seen by others", "new").unwrap();
        assert_eq!(db.has(OLD_WRAP).unwrap(), cfg!(windows));
        again(db, "new");
        assert_eq!(copies(), 0);
        let db = Db::open(&p, "new", none).unwrap();
        // Cut off before the end: the next start wipes the rest, or the next change.
        let cut_off = |db: &Db| {
            fill(db);
            let old = db.read(|t| Ok::<_, DbError>(t.get(WRAP)?.unwrap().value()[16..].to_vec()));
            let old = old.unwrap();
            db.write::<_, DbError>(|t| t.put(OLD_WRAP, &vec![old.clone()])).unwrap();
            // Its page is the last one that becomes free, and there are enough others for the end of the work.
            fill(db);
            db.write::<_, DbError>(|t| {
                let wrap = Lock::new("new", salt(&t.table)?)?.wrap(&db.key)?;
                t.set(WRAP, &wrap)
            })
            .unwrap();
            old
        };
        let left = |old: &[u8]| std::fs::read(&p).unwrap().windows(old.len()).any(|w| w == old);
        let first = cut_off(&db);
        drop(db);
        assert!(left(&first));
        let db = Db::open(&p, "new", none).unwrap();
        assert!(!db.has(OLD_WRAP).unwrap());
        drop(db);
        assert!(!left(&first));
        let db = Db::open(&p, "new", none).unwrap();
        let second = cut_off(&db);
        db.change_password("new", "newer").unwrap();
        db.change_password("newer", "new").unwrap();
        again(db, "new");
        assert!(!left(&second));
        // As after a crash: the file of a database that is still open.
        #[cfg(unix)]
        {
            let (db, crashed) = (Db::open(&p, "new", none).unwrap(), path("wiped-crash"));
            assert!(!db.has(OLD_WRAP).unwrap());
            std::fs::copy(&p, &crashed).unwrap();
            let raw = Database::open(&crashed).unwrap();
            let table = raw.begin_read().unwrap().open_table(DATA).unwrap();
            assert!(table.get(WRAP).unwrap().is_some());
            std::fs::remove_file(crashed).unwrap();
        }
        assert!(Database::open(&p).unwrap().check_integrity().unwrap());
        assert_eq!(Db::open(&p, "new", none).unwrap().get::<u8>(b"a").unwrap(), Some(1));
        std::fs::remove_file(p).unwrap();
    }

    fn none(t: &mut Tx<'_>, quiet: bool) -> Result<(), DbError> {
        t.put(b"quiet", &quiet)
    }

    /// The previous file is wiped afterwards, in another thread.
    fn wait_erased(file: &mut File) {
        use std::io::Seek;
        for _ in 0..200 {
            let mut raw = Vec::new();
            file.rewind().unwrap();
            // Windows lets nobody read it before its database is closed.
            if file.read_to_end(&mut raw).is_ok() && raw.iter().all(|b| *b == 0) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("the old database is not erased");
    }

    #[test]
    fn duress_password_replaces_the_database() {
        let dir = path("duress");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("messages");
        let raw_second = || {
            let db = Database::open(&p).unwrap();
            let table = db.begin_read().unwrap().open_table(DATA).unwrap();
            table.get(SECOND).unwrap().unwrap().value().to_vec()
        };
        drop(Db::create(&p, "старая", none, |t| t.put(b"a", &1u8)).unwrap());
        assert_eq!(raw_second().len(), SECOND_SIZE);
        let aside = set_aside(&p).unwrap().unwrap();
        assert_eq!(set_aside(&p).unwrap(), None);
        assert_eq!(aside, dir.join("messages.old1"));
        for name in ["messages.older", "messages.db.old1", "other.old1"] {
            std::fs::write(dir.join(name), "чужое").unwrap();
        }
        assert_eq!(folder(Path::new("messages")), Path::new("."));

        let secret = "x".repeat(3000);
        let db = Db::create(&p, "настоящий", none, |t| t.put(b"a", &secret)).unwrap();
        // The file must not tell whether there is a second password: neither by the names nor by the sizes.
        let shape = |db: &Db| {
            let read = db.db.lock().unwrap();
            let table = read.as_ref().unwrap().begin_read().unwrap().open_table(DATA).unwrap();
            let all = table.iter().unwrap().map(|row| row.unwrap());
            all.map(|(k, v)| (k.value().to_vec(), v.value().len())).collect::<Vec<_>>()
        };
        let without = shape(&db);
        assert!(!db.has_second().unwrap());
        for (password, second, wrong) in [
            ("нет", "другой", DbError::WrongPassword),
            ("настоящий", "настоящий", DbError::SamePassword),
        ] {
            assert_eq!(db.set_second(password, Some(second), |_| Ok(false)).err(), Some(wrong));
        }
        db.set_second("настоящий", Some("другой"), |_| Ok(false)).unwrap();
        assert!(db.has_second().unwrap());
        assert_eq!(shape(&db), without);
        assert_eq!(db.change_password("настоящий", "другой").err(), Some(DbError::SamePassword));
        // A new password and new network settings do not lose the mark.
        db.change_password("настоящий", "новый").unwrap();
        db.write::<_, DbError>(|t| t.hush(true)).unwrap();
        drop(db);
        assert_eq!(raw_second().len(), SECOND_SIZE);
        assert_eq!(Db::open(&p, "нет", none).err(), Some(DbError::WrongPassword));
        assert!(!Db::open(&p, "новый", none).unwrap().replaced);

        let mut old = [File::open(&p).unwrap(), File::open(&aside).unwrap()];
        let db = Db::open(&p, "другой", none).unwrap();
        assert!(db.replaced && !db.has_second().unwrap() && !aside.exists());
        assert_eq!(db.get::<bool>(b"quiet").unwrap(), Some(true));
        assert_eq!(db.get::<String>(b"a").unwrap(), None);
        old.iter_mut().for_each(wait_erased);
        drop(db);
        assert_eq!(Db::open(&p, "новый", none).err(), Some(DbError::WrongPassword));
        assert!(!Db::open(&p, "другой", none).unwrap().replaced, "now this is its password");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 4, "the database and other files");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn nobody_else_can_open_a_new_file() {
        use std::os::unix::fs::PermissionsExt;
        let p = path("private");
        let new = || private().create_new(true).open(&p);
        let file = new().unwrap();
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert!(new().is_err());
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    #[ignore = "fills the disk: only with TMPDIR on a small one of its own"]
    fn a_full_disk_does_not_save_the_messages() {
        let (p, filler) = (path("full"), path("filler"));
        let db = Db::create(&p, "настоящий", none, |t| t.put(b"a", &vec![7_u8; 300_000])).unwrap();
        db.set_second("настоящий", Some("другой"), |_| Ok(false)).unwrap();
        drop(db);
        let mut rest = File::create(&filler).unwrap();
        while std::io::Write::write_all(&mut rest, &[1; 512]).is_ok() {}
        let db = Db::open(&p, "другой", none).unwrap();
        assert!(db.replaced);
        assert_eq!(db.get::<Vec<u8>>(b"a").unwrap(), None);
        std::fs::remove_file(&filler).unwrap();
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn erased_is_erased_and_a_failure_is_told() {
        let p = path("erase");
        let mut file = File::create(&p).unwrap();
        file.write_all(&[7; 5000]).unwrap();
        file.seek(SeekFrom::Start(1 << 20)).unwrap();
        file.write_all(&[7; 5000]).unwrap();
        assert!(erase(File::open(&p).unwrap()).is_err(), "nothing may be written there");
        erase(File::options().read(true).write(true).open(&p).unwrap()).unwrap();
        let now = std::fs::read(&p).unwrap();
        assert!(now.len() == (1 << 20) + 5000 && now.iter().all(|b| *b == 0));
        std::fs::remove_file(&p).unwrap();
    }

    /// The duress password was given when the messages were already open.
    #[test]
    fn duress_password_works_wherever_a_password_is_asked() {
        let p = path("asked");
        let db = Db::create(&p, "настоящий", none, |t| t.put(b"a", &1u8)).unwrap();
        db.set_second("настоящий", Some("другой"), |_| Ok(false)).unwrap();
        drop(db);
        let mut old = File::open(&p).unwrap();
        let copy = std::fs::read(&p).unwrap();
        let db = Db::open(&p, "настоящий", none).unwrap();
        assert_eq!(db.check_password("другой").err(), Some(DbError::Erased));
        wait_erased(&mut old);
        assert!(db.get::<u8>(b"a").is_err() && db.write::<_, DbError>(|t| t.del(b"a")).is_err());
        let new = Db::open(&p, "другой", none).unwrap();
        assert_eq!(new.get::<bool>(b"quiet").unwrap(), Some(false));
        new.set_second("другой", Some("третий"), |_| Ok(false)).unwrap();
        new.set_second("другой", None, |_| Ok(false)).unwrap();
        assert!(!new.has_second().unwrap());
        drop(new);
        assert_eq!(Db::open(&p, "третий", none).err(), Some(DbError::WrongPassword));
        // Whatever lies there now, the erased one does not look into it.
        std::fs::write(&p, copy).unwrap();
        assert!(!db.revive());
        std::fs::remove_file(&p).unwrap();
    }

    /// Nobody may save a file of theirs under a name that we write over or erase.
    #[test]
    fn its_names_are_known_before_the_files_are_there() {
        let p = path("names");
        let near = |tail: &str| PathBuf::from(format!("{}{tail}", p.display()));
        let db = Db::create(&p, "pw", none, |_| Ok(())).unwrap();
        let ours = ["", ".keys0", ".KEYS1", ".old1", ".Old2.keys0", ".00ff00ff00ff00ff.new"];
        assert!(ours.iter().all(|tail| db.is_at(&near(tail))));
        // The small form of the last letter depends on what follows it.
        let greek = near("ΟΣ");
        let other = Db::create(&greek, "pw", none, |_| Ok(())).unwrap();
        for name in ["ΟΣ", "ος", "οσ"] {
            assert!(ours.iter().all(|tail| other.is_at(&near(&format!("{name}{tail}")))));
        }
        drop(other);
        std::fs::remove_file(&greek).unwrap();
        // This letter becomes two in capitals, and has a capital of its own besides.
        let german = near("ß");
        let other = Db::create(&german, "pw", none, |_| Ok(())).unwrap();
        assert!(["ß", "ẞ", "SS"].iter().all(|name| other.is_at(&near(&format!("{name}.keys1")))));
        drop(other);
        std::fs::remove_file(&german).unwrap();
        for theirs in [".old", ".old01", ".new", ".old1.zip", "-2", ".keys2"] {
            assert!(!db.is_at(&near(theirs)), "{theirs}");
        }
        assert!(!db.is_at(&near("-folder").join("x")), "there is no such folder");
        // A link under a name of ours leads to what is not ours.
        #[cfg(unix)]
        {
            let (link, file) = (near(".old3"), near("-photo"));
            std::fs::write(&file, "photo").unwrap();
            std::os::unix::fs::symlink(&file, &link).unwrap();
            drop(db);
            // Asked for by a link, the new one takes the place of the old one and not of the link.
            let way = near("-way");
            std::os::unix::fs::symlink(&p, &way).unwrap();
            let db = Db::create_over(&way, "new", none, |_| Ok(())).unwrap();
            assert!(way.is_symlink() && !p.is_symlink() && near(".old1").exists());
            drop(db);
            assert!(Db::open(&p, "new", none).is_ok());
            destroy(&p).unwrap();
            assert!(!link.is_symlink() && !near(".old1").exists());
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "photo");
            [file, way].iter().for_each(|p| std::fs::remove_file(p).unwrap());
        }
    }

    #[test]
    fn a_destroyed_database_leaves_nothing() {
        let p = path("destroyed");
        let near = |name: &str| p.with_file_name(name);
        drop(Db::create(&p, "первый", none, |t| t.put(b"a", &1u8)).unwrap());
        let db = Db::create_over(&p, "второй", none, |t| t.put(b"a", &2u8)).unwrap();
        let stranger = near("destroyed-not.old1");
        std::fs::write(&stranger, "чужое").unwrap();
        assert!(!put_aside(&p).is_empty());
        assert_eq!(destroy(&p), Err(DbError::Busy));
        assert_eq!(db.get::<u8>(b"a").unwrap(), Some(2));
        drop(db);
        let mut open: Vec<_> = put_aside(&p)
            .into_iter()
            .chain(with_keys(p.clone()))
            .filter_map(|p| File::open(p).ok())
            .collect();
        assert_eq!(open.len(), 2);
        destroy(&p).unwrap();
        // Whoever still has the files open finds zeros in them.
        open.iter_mut().for_each(wait_erased);
        assert!(put_aside(&p).is_empty() && !with_keys(p.clone()).any(|p| p.exists()));
        assert_eq!(std::fs::read_to_string(&stranger).unwrap(), "чужое");
        std::fs::remove_file(&stranger).unwrap();
        // There is nothing more to do, and that is no error.
        destroy(&p).unwrap();
        // Asked for by a link, it goes from where it lies. What only looks like ours stays.
        #[cfg(unix)]
        {
            let (link, dated) = (near("destroyed-link"), old_name(&p, 20_261_231));
            drop(Db::create(&p, "первый", none, |t| t.put(b"a", &1u8)).unwrap());
            drop(Db::create_over(&p, "второй", none, |t| t.put(b"a", &2u8)).unwrap());
            std::os::unix::fs::symlink(&p, &link).unwrap();
            std::fs::write(&dated, "копия").unwrap();
            assert_eq!(put_aside(&p).len(), 1);
            destroy(&link).unwrap();
            assert!(!link.is_symlink() && !p.exists() && put_aside(&p).is_empty());
            std::fs::remove_file(&dated).unwrap();
        }
        drop(Db::create(&p, "третий", none, |t| t.put(b"a", &3u8)).unwrap());
        let next_to = |tail: &str| std::path::PathBuf::from(format!("{}{tail}", p.display()));
        let drafts = [".00ff00ff00ff00ff.new", ".00ff00ff00ff00ff.new.keys0"].map(next_to);
        let foreign = [".new", ".letter.new"].map(next_to);
        drafts.iter().chain(&foreign).for_each(|p| std::fs::write(p, "след").unwrap());
        destroy(&p).unwrap();
        assert!(!drafts.iter().any(|p| p.exists()) && foreign.iter().all(|p| p.exists()));
        foreign.iter().for_each(|p| std::fs::remove_file(p).unwrap());
    }

    /// The console takes a duress password as short as a PIN. Whoever types one of them must not get what the other does.
    #[test]
    fn no_pin_is_the_other_password() {
        let (p, same) = (path("same"), Err(DbError::SamePassword));
        let db = Db::create(&p, "1111", none, |t| t.put(b"a", &1u8)).unwrap();
        let second = |new| db.set_second("1111", Some(new), |_| Ok(false));
        db.set_pin("1111", Some("2222")).unwrap();
        db.set_duress_pin("1111", Some("3333")).unwrap();
        assert_eq!((second("2222"), second("1111")), (same, same));
        second("4444").unwrap();
        assert_eq!(db.set_pin("1111", Some("4444")), same);
        assert_eq!(db.set_duress_pin("1111", Some("1111")), same);
        assert_eq!(db.change_password("1111", "3333"), same);
        // What does the same may be the same.
        db.set_duress_pin("1111", Some("4444")).unwrap();
        db.set_pin("1111", Some("1111")).unwrap();
        assert_eq!(db.check_screen("1111", false), Ok(()));
        assert_eq!(db.get::<u8>(b"a").unwrap(), Some(1));
        drop(db);
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn a_pin_opens_only_the_screen_and_not_for_ever() {
        let p = path("pin");
        let db = Db::create(&p, "настоящий", none, |t| t.put(b"a", &1u8)).unwrap();
        let wrong = Err(DbError::WrongPassword);
        assert_eq!(db.set_pin("чужой", Some("4821")), wrong);
        assert!(!db.has_pin().unwrap() && !db.takes_finger().unwrap());
        assert_eq!(db.check_screen("4821", false), wrong);
        assert_eq!(db.set_finger(Some("чужой")), wrong);
        assert!(!db.takes_finger().unwrap());
        db.set_finger(Some("настоящий")).unwrap();
        db.set_pin("настоящий", Some("4821")).unwrap();
        assert!(db.takes_pin().unwrap() && db.takes_finger().unwrap());
        // The mistake before counted: a right answer forgives them.
        assert_eq!(db.check_screen("4821", false), Ok(()));
        // It is no password.
        assert_eq!(db.check_password("4821"), wrong);
        assert_eq!(db.change_password("4821", "новый"), wrong);
        // A new password leaves it as it was.
        db.change_password("настоящий", "новый").unwrap();
        for _ in 0..SLIPS - 1 {
            assert_eq!(db.check_screen("0000", false), wrong);
        }
        assert_eq!(db.check_screen("4821", false), Ok(()));
        for _ in 0..SLIPS {
            assert!(db.takes_pin().unwrap());
            assert_eq!(db.check_screen("0000", false), wrong);
        }
        assert!(!db.takes_pin().unwrap() && db.has_pin().unwrap());
        assert!(!db.takes_finger().unwrap(), "a finger goes on where a PIN does not");
        assert_eq!(db.check_screen("4821", false), wrong);
        assert_eq!(db.check_screen("новый", false), Ok(()));
        assert_eq!(db.check_screen("4821", false), Ok(()));
        drop(db);
        assert_eq!(Db::open(&p, "4821", none).err(), Some(DbError::WrongPassword));
        let db = Db::open(&p, "новый", none).unwrap();
        assert_eq!(db.check_screen("4821", false), Ok(()));
        db.set_pin("новый", None).unwrap();
        assert!(!db.takes_pin().unwrap() && db.takes_finger().unwrap());
        db.set_second("новый", Some("другой"), |_| Ok(false)).unwrap();
        assert!(!db.takes_finger().unwrap());
        assert_eq!(db.check_screen("4821", false), wrong);
        assert_eq!(db.check_screen("другой", false), Err(DbError::Erased));
        let new = Db::open(&p, "другой", none).unwrap();
        assert!(!new.has_pin().unwrap() && !new.takes_finger().unwrap());
        drop(new);
        std::fs::remove_file(&p).unwrap();
    }

    /// Whoever has copied the file twice must not see that there is a duress password.
    #[test]
    fn two_copies_of_the_file_do_not_tell() {
        let p = path("two-copies");
        drop(Db::create(&p, "настоящий", none, |t| t.put(b"a", &1u8)).unwrap());
        let mark = || {
            let db = builder().open(&p).unwrap();
            let table = db.begin_read().unwrap().open_table(DATA).unwrap();
            table.get(SECOND).unwrap().unwrap().value().to_vec()
        };
        for second in [false, true] {
            let db = Db::open(&p, "настоящий", none).unwrap();
            if second {
                db.set_second("настоящий", Some("другой"), |_| Ok(true)).unwrap();
            }
            drop(db);
            let before = mark();
            drop(Db::open(&p, "настоящий", none).unwrap());
            assert!(before != mark() && before.len() == SECOND_SIZE);
            // Nor within one session, when the rules of Tor are saved.
            let db = Db::open(&p, "настоящий", none).unwrap();
            let changed = |t: &mut Tx<'_>| {
                let now = |t: &Tx<'_>| t.table.get(SECOND).unwrap().unwrap().value().to_vec();
                let before = now(t);
                t.hush(true)?;
                Ok::<_, DbError>(before != now(t))
            };
            assert!(db.write(changed).unwrap());
        }
        let quiet = std::cell::Cell::new(false);
        let fresh: Fresh = |t, still| t.put(b"quiet", &still);
        quiet.set(Db::open(&p, "другой", fresh).unwrap().get(b"quiet").unwrap().unwrap());
        assert!(quiet.get(), "and it still does its work");
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn a_pin_under_duress_erases_and_goes_on_working() {
        let p = path("pin-duress");
        let db = Db::create(&p, "настоящий", none, |t| t.put(b"a", &1u8)).unwrap();
        assert_eq!(db.set_duress_pin("настоящий", Some("1111")), Err(DbError::Missing));
        db.set_pin("настоящий", Some("4821")).unwrap();
        let same = Err(DbError::SamePassword);
        assert_eq!(db.set_duress_pin("настоящий", Some("4821")), same);
        // A finger is easier to force than a PIN or a password.
        let quiet = |_: &Tx<'_>| Ok(false);
        db.set_finger(Some("настоящий")).unwrap();
        db.set_second("настоящий", Some("под дулом"), quiet).unwrap();
        assert!(!db.takes_finger().unwrap() && db.takes_pin().unwrap());
        db.set_second("настоящий", None, quiet).unwrap();
        db.set_finger(Some("настоящий")).unwrap();
        db.set_duress_pin("настоящий", Some("1111")).unwrap();
        assert!(db.has_duress_pin().unwrap() && !db.takes_finger().unwrap());
        assert_eq!(db.set_pin("настоящий", Some("1111")), same);
        // Without the PIN there is nothing it could be given instead of.
        db.set_pin("настоящий", None).unwrap();
        assert!(!db.has_duress_pin().unwrap());
        assert_eq!(db.check_screen("1111", false), Err(DbError::WrongPassword));
        db.set_pin("настоящий", Some("4821")).unwrap();
        db.set_duress_pin("настоящий", Some("1111")).unwrap();
        assert_eq!(db.check_screen("4821", true), Ok(()));
        // It is a password nowhere else.
        assert_eq!(db.check_password("1111"), Err(DbError::WrongPassword));
        let old = std::io::BufReader::new(File::open(&p).unwrap());
        let draft =
            p.with_file_name(format!("{}.00ff00ff00ff00ff.new", p.file_name().unwrap().display()));
        std::fs::write(&draft, "след").unwrap();
        assert_eq!(db.check_screen("1111", true), Err(DbError::Erased));
        finish_erasing();
        assert!(!is_erasing());
        assert!(old.bytes().all(|b| b.unwrap() == 0), "the program ends before it has erased");
        assert!(!draft.exists(), "an interrupted creation has survived");
        assert!(db.get::<u8>(b"a").is_err());
        drop(db);
        let new = Db::open(&p, "1111", none).unwrap();
        assert_eq!(new.get::<bool>(b"quiet").unwrap(), Some(true));
        assert!(new.takes_pin().unwrap() && !new.has_duress_pin().unwrap());
        assert_eq!(new.check_screen("1111", false), Ok(()));
        drop(new);
        destroy(&p).unwrap();
    }

    #[test]
    fn two_duress_passwords_at_once_make_one_new_database() {
        static MADE: AtomicU64 = AtomicU64::new(0);
        let p = path("twice");
        let db = Db::create(
            &p,
            "настоящий",
            |t, quiet| {
                MADE.fetch_add(1, Ordering::Relaxed);
                none(t, quiet)
            },
            |t| t.put(b"a", &1u8),
        );
        let db = db.unwrap();
        db.set_second("настоящий", Some("другой"), |_| Ok(false)).unwrap();
        std::thread::scope(|s| {
            let ask = || db.check_password("другой").err();
            let two = [s.spawn(ask), s.spawn(ask)];
            assert!(two.into_iter().all(|t| t.join().unwrap() == Some(DbError::Erased)));
        });
        assert_eq!(MADE.load(Ordering::Relaxed), 1);
        std::fs::remove_file(&p).unwrap();
    }

    impl Db {
        fn has_record(&self) -> bool {
            self.scan::<u8>(b"zzz").unwrap().is_empty()
        }
    }

    #[test]
    fn failed_creation_leaves_nothing() {
        let dir = path("dir");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("chat.db");
        std::fs::write(dir.join("chat.new"), "чужой файл").unwrap();
        assert_eq!(Db::create(&p, "", none, |_| Err(DbError::Io)).err(), Some(DbError::Io));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "the draft is not removed");
        // A second process was faster: its database stays.
        let draft = dir.join("draft");
        std::fs::write(&draft, "поздний").unwrap();
        std::fs::write(&p, "первый").unwrap();
        assert_eq!(publish(&draft, &p), Err(DbError::Exists));
        assert_eq!(std::fs::read(&p).unwrap(), "первый".as_bytes());
        // What an earlier attempt left when it was cut off goes away with the first success.
        std::fs::remove_file(&p).unwrap();
        let left = dir.join("chat.db.00ff00ff00ff00ff.new");
        std::fs::write(&left, "обрывок").unwrap();
        std::fs::write(dir.join("chat.db.old1"), "отложенная").unwrap();
        Db::create(&p, "", none, |_| Ok(())).unwrap();
        assert!(!left.exists());
        assert!(dir.join("chat.db.old1").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A disk that has run out of space.
    #[derive(Debug, Default)]
    struct Full(redb::backends::InMemoryBackend, Arc<std::sync::atomic::AtomicBool>);

    impl redb::StorageBackend for Full {
        fn len(&self) -> Result<u64, redb::BackendError> {
            self.0.len()
        }
        fn read(&self, offset: u64, out: &mut [u8]) -> Result<(), redb::BackendError> {
            self.0.read(offset, out)
        }
        fn set_len(&self, len: u64) -> Result<(), redb::BackendError> {
            self.0.set_len(len)
        }
        fn sync_data(&self) -> Result<(), redb::BackendError> {
            self.0.sync_data()
        }
        fn write(&self, offset: u64, data: &[u8]) -> Result<(), redb::BackendError> {
            if self.1.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into());
            }
            self.0.write(offset, data)
        }
    }

    #[test]
    fn database_comes_back_after_a_full_disk() {
        let p = path("full");
        let db = Db::create(&p, "", none, |t| t.put(b"c", &1u8)).unwrap();
        let fail = || {
            let disk = Full::default();
            let full = disk.1.clone();
            let broken = Database::builder().create_with_backend(disk).unwrap();
            full.store(true, std::sync::atomic::Ordering::Relaxed);
            *db.db.lock().unwrap() = Some(Arc::new(broken));
            let put = |t: &mut Tx<'_>| t.put(b"b", &vec![7u8; 1 << 20]);
            assert_eq!(db.write::<_, DbError>(put).err(), Some(DbError::Full));
        };
        fail();
        assert_eq!(db.get::<u8>(b"c").unwrap(), Some(1));
        fail();
        db.write::<_, DbError>(|t| t.put(b"c", &2u8)).unwrap();
        *db.db.lock().unwrap() = None;
        assert_eq!(db.get::<u8>(b"c").unwrap(), Some(2));
        *db.db.lock().unwrap() = None;
        std::fs::remove_file(&p).unwrap();
        drop(Db::create(&p, "", none, |t| t.put(b"c", &3u8)).unwrap());
        assert_eq!(db.write::<_, DbError>(|t| t.put(b"c", &4u8)).err(), Some(DbError::Io));
        assert_eq!(
            Db::open(&p, "", none).unwrap().get::<u8>(b"c").unwrap(),
            Some(3),
            "the other one is untouched"
        );
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn swapped_values_are_detected_and_last_is_ordered() {
        let p = path("swap");
        let db = Db::create(&p, "", none, |_| Ok(())).unwrap();
        db.write::<_, DbError>(|t| (0..5u8).try_for_each(|i| t.put(&[1, i], &i))).unwrap();
        let last: Vec<u8> = db.last(&[1], 2).unwrap().into_iter().map(|(_, v)| v).collect();
        assert_eq!(last, [3, 4]);
        let (_db, tx) = db.begin(Database::begin_write).unwrap();
        {
            let mut t = tx.open_table(DATA).unwrap();
            let v = t.get(&[1, 0][..]).unwrap().unwrap().value().to_vec();
            t.insert(&[1, 1][..], &v[..]).unwrap();
        }
        tx.commit().unwrap();
        assert_eq!(db.get::<u8>(&[1, 1]).err(), Some(DbError::Damaged));
        std::fs::remove_file(&p).unwrap();
    }

    /// Its file must not be erased or packed under somebody who still reads or writes: see `close` and `shrink`.
    #[test]
    fn whoever_reads_or_writes_holds_the_database() {
        let p = path("held");
        let db = Db::create(&p, "", none, |t| t.put(b"zz", &1_u8)).unwrap();
        let hands = || Arc::strong_count(db.db.lock().unwrap().as_ref().unwrap());
        assert_eq!(hands(), 1);
        assert_eq!(db.read(|_| Ok(hands())), Ok(2));
        let mut looking = 0;
        db.visit::<u8>(b"zz", |_, _, _| {
            looking = hands();
            Ok(())
        })
        .unwrap();
        assert_eq!(looking, 2);
        assert_eq!(db.write::<_, DbError>(|_| Ok(hands())), Ok(2));
        assert_eq!(hands(), 1);
        std::fs::remove_file(&p).unwrap();
    }

    /// A copy of a big database is written for minutes: letters must not wait for it, and it is of one moment.
    #[test]
    fn what_would_be_left_is_read_while_others_write() {
        let p = path("after");
        let db = Db::create(&p, "", none, |t| {
            [b"z1", b"z2", b"z3"].iter().try_for_each(|key| t.put(*key, &1_u8))
        });
        let db = db.unwrap();
        let change = |t: &mut Tx<'_>| {
            t.del(b"z1")?;
            t.put(b"z2", &2_u8)?;
            t.put(b"z4", &4_u8)
        };
        let mut seen = BTreeMap::new();
        db.after::<DbError>(change, |key, value| {
            db.write::<_, DbError>(|t| t.put(b"z3", &9_u8))?;
            seen.insert(key.to_vec(), value.to_vec());
            Ok(())
        })
        .unwrap();
        let plain = |n: u8| unseal(&*db.key, b"z", &encode(&*db.key, b"z", &n).unwrap()).unwrap();
        let left =
            |key: &[u8]| seen.get(key).map(|v| v[..] == plain(u8::from(key == b"z2") + 1)[..]);
        assert_eq!((left(b"z1"), left(b"z2"), left(b"z3")), (None, Some(true), Some(true)));
        assert!(seen.contains_key(&b"z4"[..]) && !seen.keys().any(|k| LOCKS.contains(&&k[..])));
        let now = [b"z1", b"z2", b"z3", b"z4"].map(|key| db.get::<u8>(key).unwrap());
        assert_eq!(now, [Some(1), Some(1), Some(9), None]);
        std::fs::remove_file(&p).unwrap();
    }

    /// People nearby are met once a second: a visit that brings nothing must not wear the disk out.
    #[test]
    fn nothing_new_is_not_written() {
        let (_dir, a, _) = crate::testkit::setup("idle");
        a.db.write::<_, DbError>(|t| t.put(b"zz", &1_u8)).unwrap();
        // Windows lets nobody read the file of an open database: there only the commits are counted.
        let disk = || (std::fs::read(&a.db.path).unwrap_or_default(), a.db.settled());
        let before = disk();
        let seen = a.db.write::<_, DbError>(|t| {
            t.del(b"zy")?;
            t.get::<u8>(b"zz")
        });
        assert_eq!(seen.unwrap(), Some(1));
        assert!(disk() == before);
        // The mark of this opening waits for the first real change too.
        a.db.claimed.store(false, Ordering::Relaxed);
        a.db.write::<_, DbError>(|t| t.del(b"zy")).unwrap();
        assert!(disk() == before && !a.db.claimed.load(Ordering::Relaxed));
        a.db.write::<_, DbError>(|t| t.del(b"zz")).unwrap();
        assert!(disk() != before && !a.db.has(b"zz").unwrap());
        assert!(a.db.claimed.load(Ordering::Relaxed));
    }

    /// RFC 9106, section 5.3: the official Argon2id vector.
    #[test]
    fn argon2id_vector() {
        let params = argon2::ParamsBuilder::new()
            .m_cost(32)
            .t_cost(3)
            .p_cost(4)
            .data(argon2::AssociatedData::new(&[4; 12]).unwrap())
            .output_len(32)
            .build()
            .unwrap();
        let a =
            Argon2::new_with_secret(&[3; 8], Algorithm::Argon2id, Version::V0x13, params).unwrap();
        let mut out = [0; 32];
        a.hash_password_into(&[1; 32], &[2; 16], &mut out).unwrap();
        let hex: String = out.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "0d640df58d78766c08c037a34a8b53c9d01ef0452d75b65eb52520e96b01e659");
    }
}
