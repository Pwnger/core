//! §10.3: keys of the files that must be able to vanish: one-time letters, and everything not sent yet,
//! since it may become one. The database never erases in place, so these keys lie outside it, in two
//! small files written in turn. Each begins with noise, and without all of it the rest cannot be read.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use msgr_guard::{Secret, Vault};
use msgr_net::crypto::{Key, expand, fill_random, h384};
use zeroize::Zeroizing;

use crate::db::{DbError, decode, encode, folder, overwrite, private};

const NOISE: usize = 128 << 10;
const NAME: &[u8] = b"keyring";

type Files = BTreeMap<u64, Key>;

pub(crate) struct Keyring {
    /// Empty once another database has taken the place of ours.
    state: Mutex<Option<State>>,
    /// One opening at a time: a failed one puts the key back, and that must not touch the next one.
    pub opening: Mutex<()>,
}

struct State {
    paths: [PathBuf; 2],
    key: Arc<Vault>,
    /// Its parity says which of the two files is the current one.
    turn: u64,
    // shortcut: the whole table is written on every change, fine for thousands of waiting files.
    files: Files,
    /// Being looked at: on the disk these keys are gone already.
    opened: HashMap<u64, Key>,
    /// Of those, the ones whose opening has failed: they return to the disk with the next change.
    back: BTreeSet<u64>,
    /// Deleted, but the disk has not taken it yet.
    gone: BTreeSet<u64>,
    /// The previous file still holds what is gone from the current one.
    stale: bool,
    /// A table that was given up may still be read as the newest one: the next write has to go over it.
    torn: bool,
}

/// The two files of the database `db`.
pub(crate) fn beside(db: &Path) -> [PathBuf; 2] {
    ["keys0", "keys1"].map(|ext| {
        let mut name = db.as_os_str().to_owned();
        name.push(format!(".{ext}"));
        name.into()
    })
}

fn disk(e: std::io::Error) -> DbError {
    e.into()
}

/// Without this a new file may lose its name together with the power.
pub(crate) fn sync_folder(path: &Path) -> Result<(), DbError> {
    let done = File::open(folder(path)).and_then(|dir| dir.sync_all());
    // Only Unix lets a directory be opened.
    if cfg!(unix) { done.map_err(disk) } else { Ok(()) }
}

fn table_key(key: &Vault, noise: &[u8]) -> Result<Key, DbError> {
    let noise = h384(&[noise]).0;
    Ok(key.with(|key| {
        let both = Zeroizing::new([&key[..], &noise].concat());
        expand(&both, &[b"msgr/v1/keyring"])
    })?)
}

/// `None`: not ours, wiped, or the write was cut short.
fn parse(raw: &[u8], key: &Vault) -> Option<(u64, Files)> {
    let (noise, sealed) = raw.split_at_checked(NOISE)?;
    decode(&table_key(key, noise).ok()?, NAME, sealed).ok()
}

impl State {
    fn new(db: &Path, key: &Arc<Vault>) -> Self {
        let (files, opened, gone) = (Files::new(), HashMap::new(), BTreeSet::new());
        Self {
            paths: beside(db),
            key: key.clone(),
            turn: 0,
            files,
            opened,
            gone,
            back: BTreeSet::new(),
            stale: false,
            torn: false,
        }
    }

    /// What can be read of the two files, the newest last.
    fn tables(&self) -> Result<Vec<(u64, Files)>, DbError> {
        let mut all = Vec::new();
        for path in &self.paths {
            // Somebody else has put it there, and we would write over what it leads to.
            if path.is_symlink() {
                return Err(DbError::Io);
            }
            match std::fs::read(path) {
                Ok(raw) => all.extend(parse(&raw, &self.key)),
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                // The keys may well be there: better not to open at all than to drop their files.
                Err(e) => return Err(disk(e)),
            }
        }
        all.sort_by_key(|(turn, _)| *turn);
        Ok(all)
    }

    /// The current file and the previous one.
    fn pair(&self) -> (&Path, &Path) {
        let [even, odd] = &self.paths;
        if self.turn.is_multiple_of(2) { (even, odd) } else { (odd, even) }
    }

    /// Leaves the previous file as it is: until the new one is on the disk, it is all we have.
    fn write(&mut self, files: Files) -> Result<(), DbError> {
        let mut noise = Zeroizing::new(vec![0; NOISE]);
        fill_random(&mut noise)?;
        let sealed = encode(&table_key(&self.key, &noise)?, NAME, &(self.turn + 1, &files))?;
        self.turn += 1;
        let path = self.pair().0;
        let done = private().create(true).truncate(false).open(path);
        let done = done.and_then(|mut file| {
            file.write_all(&noise)?;
            file.write_all(&sealed)?;
            file.set_len((NOISE + sealed.len()) as u64)?;
            file.sync_all()
        });
        let done = done.map_err(disk).and_then(|()| sync_folder(path));
        if done.is_err() {
            // It may be whole all the same, and then the next start would believe it.
            let cut = File::options().write(true).open(path);
            let cut = cut.and_then(|file| file.set_len(0).and_then(|()| file.sync_all()));
            self.torn = cut.is_err();
            self.turn -= 1;
            return done;
        }
        self.torn = false;
        self.files = files;
        Ok(())
    }

    fn wipe_previous(&self) -> Result<(), DbError> {
        match File::options().read(true).write(true).open(self.pair().1) {
            Ok(file) => overwrite(file, false).map_err(disk),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(disk(e)),
        }
    }

    /// Done as soon as the new table is on the disk. `stale` tells whether the previous one is still to be wiped.
    fn change(&mut self, f: impl FnOnce(&mut Files)) -> Result<(), DbError> {
        let mut files = self.files.clone();
        let back = |file: &u64| Some((*file, self.opened.get(file)?.clone()));
        files.extend(self.back.iter().filter_map(back));
        f(&mut files);
        files.retain(|file, _| !self.gone.contains(file));
        if files != self.files || self.torn {
            self.write(files)?;
            self.stale = true;
        }
        // Again if the disk has refused it the last time.
        self.stale = self.stale && self.wipe_previous().is_err();
        self.gone.clear();
        // Only now: until the disk has taken them back, memory is the only place.
        for file in std::mem::take(&mut self.back) {
            self.opened.remove(&file);
        }
        Ok(())
    }
}

impl Keyring {
    /// For a new database: nothing is on the disk until the first key.
    pub fn new(db: &Path, key: &Arc<Vault>) -> Self {
        Self::of(State::new(db, key))
    }

    fn of(state: State) -> Self {
        Self { state: Mutex::new(Some(state)), opening: Mutex::default() }
    }

    pub fn load(db: &Path, key: &Arc<Vault>) -> Result<Self, DbError> {
        let mut state = State::new(db, key);
        let mut all = state.tables()?;
        let both = all.len() == 2;
        if let Some(last) = all.pop() {
            (state.turn, state.files) = last;
        }
        if both {
            // The later one may still be only in the memory of the system.
            let last = state.pair().0;
            // For writing, although nothing is written: Windows refuses otherwise.
            File::options()
                .write(true)
                .open(last)
                .and_then(|file| file.sync_all())
                .map_err(disk)?;
            sync_folder(last)?;
            // A bad block in the old table is no reason to keep people from their letters.
            state.stale = state.wipe_previous().is_err();
        }
        Ok(Self::of(state))
    }

    /// While the database was closed after a failure of the disk, another copy of the program may have used it.
    pub fn catch_up(&self) -> Result<(), DbError> {
        self.with(|s| {
            // A table that was given up is one of our own.
            let known = s.turn + u64::from(s.torn);
            if let Some(newest) = s.tables()?.pop().filter(|(turn, _)| *turn > known) {
                (s.turn, s.files) = newest;
            }
            Ok(())
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Option<State>>, DbError> {
        self.state.lock().map_err(|_| DbError::Io)
    }

    fn with<T>(&self, f: impl FnOnce(&mut State) -> Result<T, DbError>) -> Result<T, DbError> {
        f(self.lock()?.as_mut().ok_or(DbError::Io)?)
    }

    pub fn add(&self, file: u64, key: Key) -> Result<(), DbError> {
        self.with(|s| s.change(|files| _ = files.insert(file, key)))
    }

    pub fn get(&self, file: u64) -> Option<Key> {
        let lock = self.lock().ok()?;
        let state = lock.as_ref()?;
        state.files.get(&file).or_else(|| state.opened.get(&file)).cloned()
    }

    pub fn all(&self) -> Vec<u64> {
        self.with(|s| Ok(s.files.keys().copied().collect())).unwrap_or_default()
    }

    /// From here on the key is only in memory.
    pub fn open(&self, file: u64) -> Result<(), DbError> {
        self.with(|s| {
            let key = s.files.get(&file).cloned();
            s.opened.extend(key.map(|key| (file, key)));
            s.back.remove(&file);
            s.change(|files| _ = files.remove(&file))?;
            // Nothing may be shown while the key can still be found in the previous table.
            if s.stale {
                s.wipe_previous()?;
                s.stale = false;
            }
            Ok(())
        })
    }

    /// The opening has failed: nothing was shown. If the disk refuses the key now, it goes back with the next change.
    pub fn take_back(&self, file: u64) {
        let _ = self.with(|s| {
            s.back.insert(file);
            s.change(|_| ())
        });
    }

    /// The viewing is over, whatever happens to the file on the disk.
    pub fn shut(&self, file: u64) {
        let _ = self.with(|s| {
            s.opened.remove(&file);
            Ok(())
        });
    }

    /// These files are deleted. What the disk refuses now is done with the next change or start.
    pub fn forget(&self, gone: &[u64]) {
        let _ = self.with(|s| {
            s.opened.retain(|file, _| !gone.contains(file));
            s.gone.extend(gone);
            s.change(|_| ())
        });
    }

    /// Another database is here now, and these files are not ours to write.
    pub fn close(&self) {
        if let Ok(mut state) = self.lock() {
            *state = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use msgr_net::crypto::random;

    use super::*;
    use crate::testkit::people;

    fn some() -> Key {
        Zeroizing::new(random().unwrap())
    }

    fn main() -> Arc<Vault> {
        Arc::new(Vault::of(&some()))
    }

    fn read(path: &Path, key: &Vault) -> Option<(u64, Files)> {
        parse(&std::fs::read(path).ok()?, key)
    }

    /// The folder was not synced, and the table given up for that could not be cut either.
    #[test]
    fn a_table_that_was_given_up_is_written_over() {
        let (dir, key, one) = (people("keyring-torn", 0).0, main(), some());
        let db = dir.0.join("db");
        let ring = Keyring::new(&db, &key);
        ring.add(1, one.clone()).unwrap();
        let give_up = |s: &mut State| {
            let before = (s.files.clone(), s.turn);
            s.write(Files::new())?;
            ((s.files, s.turn), s.torn) = (before, true);
            s.opened.insert(1, one.clone());
            Ok(())
        };
        ring.with(give_up).unwrap();
        ring.take_back(1);
        assert_eq!(Keyring::load(&db, &key).unwrap().all(), [1]);
    }

    /// The disk has refused the key of an opening that failed, and then it works again.
    #[test]
    fn a_key_that_could_not_return_goes_with_the_next_one() {
        let (dir, key) = (people("keyring-back", 0).0, main());
        let db = dir.0.join("db");
        let ring = Keyring::new(&db, &key);
        ring.add(1, some()).unwrap();
        let refused = |ring: &Keyring| {
            let next = ring.with(|s| Ok(s.pair().1.to_owned())).unwrap();
            _ = std::fs::remove_file(&next);
            std::fs::create_dir(&next).unwrap();
            ring.take_back(1);
            std::fs::remove_dir(&next).unwrap();
        };
        ring.open(1).unwrap();
        refused(&ring);
        assert!(ring.get(1).is_some() && Keyring::load(&db, &key).unwrap().all().is_empty());
        ring.add(2, some()).unwrap();
        assert_eq!(Keyring::load(&db, &key).unwrap().all(), [1, 2]);
        // Opened once more before that, it does not return.
        ring.open(1).unwrap();
        refused(&ring);
        ring.open(1).unwrap();
        ring.add(3, some()).unwrap();
        assert_eq!(Keyring::load(&db, &key).unwrap().all(), [2, 3]);
        assert!(ring.get(1).is_some());
    }

    #[test]
    fn a_forgotten_key_is_on_the_disk_no_more() {
        let (dir, key, one, two) = (people("keyring", 0).0, main(), some(), some());
        let db = dir.0.join("db");
        let ring = Keyring::new(&db, &key);
        ring.forget(&[7]);
        assert!(beside(&db).iter().all(|p| !p.exists()), "nothing to keep");
        ring.add(1, one.clone()).unwrap();
        ring.add(2, two.clone()).unwrap();
        ring.open(1).unwrap();
        assert_eq!((ring.get(1), ring.get(2)), (Some(one.clone()), Some(two.clone())));
        let tables = || beside(&db).map(|p| read(&p, &key).map(|(_, files)| files));
        let left = Files::from([(2, two.clone())]);
        let mut seen: Vec<_> = tables().into_iter().flatten().collect();
        assert_eq!(seen.pop(), Some(left.clone()));
        assert!(seen.is_empty(), "the previous table is wiped");
        // The opening has failed after all.
        ring.take_back(1);
        ring.take_back(1);
        assert_eq!(Keyring::load(&db, &key).unwrap().all(), [1, 2]);
        ring.open(1).unwrap();
        ring.forget(&[1]);
        assert_eq!(ring.get(1), None);
        assert_eq!(Keyring::load(&db, &key).unwrap().all(), [2]);
        assert_eq!(Keyring::load(&db, &main()).unwrap().all(), [0u64; 0], "another database");
        // The disk refuses for a while: what was deleted goes with the next change, what was opened stays.
        ring.add(4, one.clone()).unwrap();
        let next = beside(&db).into_iter().find(|p| read(p, &key).is_none()).unwrap();
        std::fs::remove_file(&next).unwrap();
        std::fs::create_dir(&next).unwrap();
        ring.forget(&[4]);
        assert!(ring.open(2).is_err());
        ring.take_back(2);
        std::fs::remove_dir(&next).unwrap();
        assert_eq!(Keyring::load(&db, &key).unwrap().all(), [2, 4]);
        ring.add(5, one.clone()).unwrap();
        assert_eq!(Keyring::load(&db, &key).unwrap().all(), [2, 5]);
        ring.close();
        assert!(ring.get(2).is_none() && ring.add(3, one).is_err());
    }

    /// The disk takes the new table and refuses to wipe the previous one.
    #[test]
    fn a_previous_table_is_wiped_at_the_next_chance() {
        let (dir, key) = (people("keyring-wipe", 0).0, main());
        let db = dir.0.join("db");
        let ring = Keyring::new(&db, &key);
        ring.add(1, some()).unwrap();
        ring.add(2, some()).unwrap();
        let whole = || beside(&db).iter().filter(|p| read(p, &key).is_some()).count();
        assert_eq!(whole(), 1);
        let old = beside(&db).into_iter().find(|p| read(p, &key).is_none()).unwrap();
        let now = beside(&db).into_iter().find(|p| read(p, &key).is_some()).unwrap();
        std::fs::copy(&now, &old).unwrap();
        ring.with(|s| {
            s.stale = true;
            Ok(())
        })
        .unwrap();
        // Nothing to change in the table itself.
        ring.forget(&[7]);
        assert_eq!(whole(), 1);
        // It cannot be wiped at all: new files are taken, but nothing is opened.
        let refuse = |ring: &Keyring| {
            let now = beside(&db).into_iter().find(|p| read(p, &key).is_some()).unwrap();
            std::fs::remove_file(&now).unwrap();
            std::fs::create_dir(&now).unwrap();
            ring.with(|s| Ok(s.pair().0 == now)).unwrap().then_some(now).unwrap()
        };
        let wall = refuse(&ring);
        ring.add(3, some()).unwrap();
        std::fs::remove_dir(&wall).unwrap();
        ring.forget(&[7]);
        let wall = refuse(&ring);
        assert!(ring.open(1).is_err());
        std::fs::remove_dir(&wall).unwrap();
        ring.take_back(1);
        assert_eq!(Keyring::load(&db, &key).unwrap().all(), [1, 2, 3]);
        ring.open(1).unwrap();
        assert_eq!(Keyring::load(&db, &key).unwrap().all(), [2, 3]);
    }

    #[test]
    fn a_crash_leaves_one_whole_table() {
        let (dir, key, one) = (people("keyring-crash", 0).0, main(), some());
        let db = dir.0.join("db");
        let ring = Keyring::new(&db, &key);
        ring.add(1, one).unwrap();
        let before = beside(&db).map(|p| std::fs::read(p).ok());
        ring.open(1).unwrap();
        let after = beside(&db).map(|p| std::fs::read(p).unwrap());
        let put = |files: [Option<&[u8]>; 2]| {
            for (path, bytes) in beside(&db).iter().zip(files) {
                let _ = std::fs::remove_file(path);
                if let Some(bytes) = bytes {
                    std::fs::write(path, bytes).unwrap();
                }
            }
        };
        // Turn 1 is odd, turn 2 is even. Killed before the old table was wiped:
        put([Some(&after[0]), before[1].as_deref()]);
        assert!(Keyring::load(&db, &key).unwrap().all().is_empty());
        assert!(read(&beside(&db)[1], &key).is_none(), "wiped at the start");
        // Killed while the new one was being written:
        put([Some(&after[0][..NOISE + 40]), before[1].as_deref()]);
        assert_eq!(Keyring::load(&db, &key).unwrap().all(), [1]);
        // Without any part of the noise the table says nothing.
        let mut damaged = before[1].clone().unwrap();
        damaged[NOISE / 2] ^= 1;
        put([None, Some(&damaged)]);
        assert!(Keyring::load(&db, &key).unwrap().all().is_empty());
        // The disk does not answer: that is no reason to think there are no keys.
        std::fs::remove_file(&beside(&db)[1]).unwrap();
        std::fs::create_dir(&beside(&db)[1]).unwrap();
        assert_eq!(Keyring::load(&db, &key).err(), Some(DbError::Io));
        #[cfg(unix)]
        {
            std::fs::remove_dir(&beside(&db)[1]).unwrap();
            std::os::unix::fs::symlink(db.with_extension("photo"), &beside(&db)[1]).unwrap();
            assert_eq!(
                Keyring::load(&db, &key).err(),
                Some(DbError::Io),
                "a link of somebody else"
            );
        }
    }
}
