//! The main keys in memory, and the process that holds them: docs/adr/035-memory.md. Administrators, the kernel and a
//! sleep that writes all memory to the disk are beyond this.

use std::convert::Infallible;
use std::hint::black_box;
use std::io::Write;
use std::sync::Once;

use zeroize::Zeroizing;

#[cfg(unix)]
#[path = "unix.rs"]
mod system;
#[cfg(windows)]
#[path = "windows.rs"]
mod system;

/// Closes this process to the other programs of the same user: they can neither read its memory nor leave a dump of it.
/// To be called before the first secret is here. What the system refuses does not stop the program.
pub fn harden() {
    if let Err(e) = system::harden() {
        warn(format_args!("the memory of this process is not protected: {e}"));
    }
}

/// Not `eprintln!`: with nowhere to write that one ends the program.
fn warn(what: std::fmt::Arguments<'_>) {
    let _ = writeln!(std::io::stderr(), "! {what}");
}

/// A key of 32 bytes that is shown only for a moment.
pub trait Secret {
    fn with<T>(&self, f: impl FnOnce(&[u8; 32]) -> T) -> T;
}

impl Secret for Zeroizing<[u8; 32]> {
    fn with<T>(&self, f: impl FnOnce(&[u8; 32]) -> T) -> T {
        f(self)
    }
}

/// The size of a key, and of the piece of a page that is asked for: the system takes whole pages.
const LEN: usize = 32;

/// As everywhere in Rust, without memory the program ends.
fn no_memory() -> ! {
    std::alloc::handle_alloc_error(std::alloc::Layout::new::<[u8; LEN]>())
}

/// The keys may be swapped out to the disk. Once is enough: the next key would say the same.
fn unlocked(e: &std::io::Error) {
    static TOLD: Once = Once::new();
    TOLD.call_once(|| warn(format_args!("the system does not lock the keys in memory: {e}")));
}

/// A main key, in a page of its own that is neither swapped out nor put into a dump. On Windows, where a dump takes
/// everything, the page holds it encrypted.
pub struct Vault(system::Page);

impl Vault {
    /// The key is made right in its place, so that no other copy is ever there.
    pub fn new<E>(fill: impl FnOnce(&mut [u8; 32]) -> Result<(), E>) -> Result<Self, E> {
        let mut page = system::Page::new();
        clean(|| fill(page.open()))?;
        page.seal();
        Ok(Self(page))
    }

    /// A copy. The one it is made from has to wipe itself.
    pub fn of(key: &[u8; 32]) -> Self {
        let Ok(vault) = Self::new::<Infallible>(|out| {
            out.copy_from_slice(key);
            Ok(())
        });
        vault
    }
}

impl Secret for Vault {
    fn with<T>(&self, f: impl FnOnce(&[u8; 32]) -> T) -> T {
        clean(|| self.0.show(f))
    }
}

/// Runs `f` and writes over what it has left on the stack: a cipher spreads its key there, and nobody wipes that.
fn clean<T>(f: impl FnOnce() -> T) -> T {
    #[inline(never)]
    fn run<T>(f: impl FnOnce() -> T) -> T {
        f()
    }
    #[inline(never)]
    fn wipe() {
        black_box(&mut [0_u8; 16 << 10]);
        #[cfg(test)]
        tests::WIPED.set(tests::WIPED.get() + 1);
    }
    /// After a panic too.
    struct After;
    impl Drop for After {
        fn drop(&mut self) {
            wipe();
        }
    }
    let _after = After;
    run(f)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::cell::Cell;

    use super::*;

    thread_local! { pub static WIPED: Cell<u32> = const { Cell::new(0) }; }

    /// Where no memory may be locked the program goes on, and says so once.
    #[test]
    fn a_refusal_of_the_system_is_told_and_survived() {
        for _ in 0..2 {
            unlocked(&std::io::ErrorKind::PermissionDenied.into());
        }
        assert!(Vault::of(&[5; 32]).with(|k| *k == [5; 32]));
    }

    #[test]
    fn a_key_comes_back_as_it_was() {
        let key = Vault::new::<()>(|out| {
            assert_eq!(*out, [0; 32]);
            out.copy_from_slice(&[7; 32]);
            Ok(())
        })
        .unwrap();
        for _ in 0..3 {
            assert!(key.with(|k| *k == [7; 32]));
        }
        assert!(std::thread::spawn(move || key.with(|k| *k == [7; 32])).join().unwrap());
        assert!(Vault::new(|_| Err(())).is_err());
        let (key, before) = (Vault::of(&[6; 32]), WIPED.get());
        let fall = || key.with(|_| std::panic::resume_unwind(Box::new(())));
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(fall)).is_err());
        assert_eq!(WIPED.get(), before + 1, "the stack is wiped after a panic too");
        assert!(Vault::of(&[8; 32]).with(|k| *k == [8; 32]));
        assert_eq!(Zeroizing::new([1; 32]).with(|k| *k), [1; 32]);
    }
}
