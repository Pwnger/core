//! Linux, Android and macOS.
#![allow(unsafe_code)]

use std::io;
use std::ptr::NonNull;

#[cfg(any(target_os = "linux", target_os = "android"))]
use rustix::mm::{Advice, madvise};
use rustix::mm::{MapFlags, ProtFlags, mlock, mmap_anonymous, munmap};
#[cfg(any(target_os = "linux", target_os = "android"))]
use rustix::process::{DumpableBehavior, set_dumpable_behavior};
use rustix::process::{Resource, Rlimit, setrlimit};
use zeroize::Zeroize;

use crate::{LEN, no_memory, unlocked};

/// Linux pays no heed to the limit when a dump goes to a program, and asks this flag instead. It also closes
/// `/proc/<pid>/mem` and debugging. On a Mac that is what the hardened runtime is for.
pub fn harden() -> io::Result<()> {
    // Each of the two helps without the other.
    let limit = setrlimit(Resource::Core, Rlimit { current: Some(0), maximum: Some(0) });
    #[cfg(any(target_os = "linux", target_os = "android"))]
    set_dumpable_behavior(DumpableBehavior::NotDumpable)?;
    Ok(limit?)
}

pub struct Page(NonNull<[u8; LEN]>);

// SAFETY: the page belongs to this value alone, and is written only through `&mut`.
unsafe impl Send for Page {}
// SAFETY: the same.
unsafe impl Sync for Page {}

impl Page {
    pub fn new() -> Self {
        let access = ProtFlags::READ | ProtFlags::WRITE;
        // SAFETY: a new mapping at a place that the system chooses.
        let at = unsafe { mmap_anonymous(std::ptr::null_mut(), LEN, access, MapFlags::PRIVATE) };
        let at = at.unwrap_or_else(|_| no_memory());
        // Where the limit is zero the key is still wiped and kept out of dumps.
        // SAFETY: the page just made.
        if let Err(e) = unsafe { mlock(at, LEN) } {
            unlocked(&e.into());
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        for advice in [Advice::LinuxDontDump, Advice::LinuxWipeOnFork] {
            // SAFETY: the same page, and neither advice changes what we see in it.
            let _ = unsafe { madvise(at, LEN, advice) };
        }
        Self(NonNull::new(at.cast()).unwrap_or_else(|| no_memory()))
    }

    pub fn open(&mut self) -> &mut [u8; LEN] {
        // SAFETY: a page of ours, longer than this and filled with zeros by the system.
        unsafe { self.0.as_mut() }
    }

    pub fn seal(&mut self) {}

    pub fn show<T>(&self, f: impl FnOnce(&[u8; LEN]) -> T) -> T {
        // SAFETY: nobody writes while there are shared references to the value.
        f(unsafe { self.0.as_ref() })
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        self.open().zeroize();
        // SAFETY: mapped in `new`, and nothing points there any more.
        let _ = unsafe { munmap(self.0.as_ptr().cast(), LEN) };
    }
}

#[cfg(all(test, target_os = "linux"))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// The flags of the page that holds this address, as the system itself names them.
    fn flags(at: usize) -> String {
        let all = std::fs::read_to_string("/proc/self/smaps").unwrap();
        let mut ours = false;
        for line in all.lines() {
            let range = line.split(' ').next().unwrap().split_once('-');
            let ends = range.map(|(a, b)| [a, b].map(|n| usize::from_str_radix(n, 16)));
            if let Some([Ok(from), Ok(to)]) = ends {
                ours = (from..to).contains(&at);
            } else if let Some(flags) = line.strip_prefix("VmFlags:").filter(|_| ours) {
                return flags.to_owned();
            }
        }
        String::new()
    }

    #[test]
    fn the_page_stays_out_of_dumps_and_of_the_swap() {
        let page = Page::new();
        let flags = flags(page.0.as_ptr() as usize);
        for flag in ["lo", "dd", "wf"] {
            assert!(flags.split(' ').any(|f| f == flag), "{flag}: {flags}");
        }
    }

    #[test]
    fn nobody_may_look_into_the_process() {
        assert_eq!(rustix::process::dumpable_behavior().unwrap(), DumpableBehavior::Dumpable);
        harden().unwrap();
        assert_eq!(rustix::process::dumpable_behavior().unwrap(), DumpableBehavior::NotDumpable);
        assert_eq!(rustix::process::getrlimit(Resource::Core).maximum, Some(0));
    }
}
