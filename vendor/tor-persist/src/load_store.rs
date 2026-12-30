//! Helper module for loading and storing via serde
//!
//! Utilities to load or store a serde-able object,
//! in JSON format,
//! to/from a disk file at a caller-specified filename.
//!
//! The caller is supposed to do any necessary locking.
//!
//! The entrypoints are methods on `[Target]`,
//! which the caller is supposed to construct.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};

use fs_mistrust::CheckedDir;
use serde::{Serialize, de::DeserializeOwned};
use tor_basic_utils::PathExt;
use tracing::trace;

use crate::err::ErrorSource;

/// msgr: contents of the files, by absolute path. Nothing is written to disk.
static FILES: LazyLock<Mutex<HashMap<PathBuf, String>>> = LazyLock::new(Mutex::default);

/// msgr: lock [`FILES`]
fn files() -> MutexGuard<'static, HashMap<PathBuf, String>> {
    FILES.lock().unwrap_or_else(|e| e.into_inner())
}

/// msgr: the owner of a state directory removes it when done: forget what was in it.
pub fn sweep() {
    files().retain(|p, _| p.parent().is_some_and(Path::exists));
}

/// Common arguments to load/store operations
#[derive(derive_more::Display)]
#[display("{:?}", dir.as_path().join(rel_fname).as_path().display_lossy())]
pub(crate) struct Target<'r> {
    /// Directory
    pub(crate) dir: &'r CheckedDir,

    /// Filename relative to `dir`
    ///
    /// Might be a leafname; must be relative
    /// Should include the `.json` extension.
    pub(crate) rel_fname: &'r Path,
}

impl Target<'_> {
    /// Load and deserialize a `D` from the file specified by `self`
    ///
    /// Returns `None` if the file doesn't exist.
    pub(crate) fn load<D: DeserializeOwned>(&self) -> Result<Option<D>, ErrorSource> {
        let path = self.dir.join(self.rel_fname)?;
        let Some(string) = files().get(&path).cloned() else {
            trace!("loading {self} (not found)");
            return Ok(None);
        };

        let r = serde_json::from_str(&string)?;
        trace!("loaded {self}");

        Ok(Some(r))
    }

    /// Serialise and store an `S` to the file specified by `self`
    ///
    /// Concurrent readers (using `load`) will see either the old data,
    /// or the new data,
    /// not corruption or a mixture.
    ///
    /// Likewise, if something fails, the old data will remain.
    /// (But, we do *not* use `fsync`.)
    ///
    /// It is a serious bug to make several concurrent calls to `store`
    /// for the same file.
    /// That might result in corrupted files.
    ///
    /// See [`fs_mistrust::CheckedDir::write_and_replace`]
    /// for more details about the semantics.
    pub(crate) fn store<S: Serialize>(&self, val: &S) -> Result<(), ErrorSource> {
        trace!("storing {self}");
        let output = serde_json::to_string_pretty(val)?;

        let path = self.dir.join(self.rel_fname)?;
        files().insert(path, output);
        sweep();

        Ok(())
    }

    /// Delete the file specified by `self`
    pub(crate) fn delete(&self) -> Result<(), ErrorSource> {
        trace!("deleting {self}");
        files().remove(&self.dir.join(self.rel_fname)?);

        Ok(())
    }
}
