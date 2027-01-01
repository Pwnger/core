//! Windows.
#![allow(unsafe_code)]

use std::io;
use std::ptr::{NonNull, null, null_mut};

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::Cryptography::{
    CRYPTPROTECTMEMORY_SAME_PROCESS, CryptProtectMemory, CryptUnprotectMemory,
};
use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, SetKernelObjectSecurity};
use windows_sys::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualLock,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use zeroize::{Zeroize, Zeroizing};

use crate::{LEN, no_memory, unlocked};

/// Who may do what with this process, and nothing is inherited. The owner, that is every program of the same person, may
/// wait for it, learn its name and end it (`SYNCHRONIZE`, `PROCESS_QUERY_LIMITED_INFORMATION`, `PROCESS_TERMINATE`);
/// named as `OW`, they may not change this list either. The system itself may do everything, as it could anyway.
const LIST: &str = "D:P(A;;0x101001;;;OW)(A;;GA;;;SY)";

pub fn harden() -> io::Result<()> {
    // A report of a crash carries pieces of memory.
    // SAFETY: takes only a number.
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX) };
    let text: Vec<u16> = LIST.encode_utf16().chain([0]).collect();
    let mut list = null_mut();
    // SAFETY: a string that ends with zero, and a place for the answer.
    let made = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            SDDL_REVISION_1,
            &raw mut list,
            null_mut(),
        )
    };
    if made == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: our own process and the list that the system has just made.
    let set =
        unsafe { SetKernelObjectSecurity(GetCurrentProcess(), DACL_SECURITY_INFORMATION, list) };
    let done = if set == 0 { Err(io::Error::last_os_error()) } else { Ok(()) };
    // SAFETY: made by the call above, which asks to free it so.
    unsafe { LocalFree(list) };
    done
}

pub struct Page {
    at: NonNull<[u8; LEN]>,
    /// What lies there is encrypted with a key that the system keeps for this process.
    sealed: bool,
}

// SAFETY: the page belongs to this value alone, and is written only through `&mut`.
unsafe impl Send for Page {}
// SAFETY: the same.
unsafe impl Sync for Page {}

impl Page {
    pub fn new() -> Self {
        // SAFETY: a new page at a place that the system chooses.
        let at = unsafe { VirtualAlloc(null(), LEN, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        let at: NonNull<[u8; LEN]> = NonNull::new(at.cast()).unwrap_or_else(|| no_memory());
        // Without room for it the key is still encrypted there.
        // SAFETY: the page just made.
        if unsafe { VirtualLock(at.as_ptr().cast(), LEN) } == 0 {
            unlocked(&io::Error::last_os_error());
        }
        Self { at, sealed: false }
    }

    pub fn open(&mut self) -> &mut [u8; LEN] {
        // SAFETY: a page of ours, longer than this and filled with zeros by the system.
        unsafe { self.at.as_mut() }
    }

    pub fn seal(&mut self) {
        let len = LEN as u32;
        // SAFETY: 32 bytes of ours, a multiple of the block that the call asks for.
        self.sealed = unsafe {
            CryptProtectMemory(self.at.as_ptr().cast(), len, CRYPTPROTECTMEMORY_SAME_PROCESS) != 0
        };
    }

    /// In a copy: others may be reading the page at this moment.
    pub fn show<T>(&self, f: impl FnOnce(&[u8; LEN]) -> T) -> T {
        // SAFETY: nobody writes while there are shared references to the value.
        let mut key = Zeroizing::new(unsafe { *self.at.as_ref() });
        if self.sealed {
            let len = LEN as u32;
            // SAFETY: 32 bytes of ours that were encrypted by this very process.
            let shown = unsafe {
                CryptUnprotectMemory(key.as_mut_ptr().cast(), len, CRYPTPROTECTMEMORY_SAME_PROCESS)
            };
            // With a wrong key whatever is written now could never be read.
            if shown == 0 {
                std::process::abort();
            }
        }
        f(&key)
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        self.open().zeroize();
        // SAFETY: made in `new`, and nothing points there any more.
        unsafe { VirtualFree(self.at.as_ptr().cast(), 0, MEM_RELEASE) };
    }
}
