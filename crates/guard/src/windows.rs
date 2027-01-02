//! Windows.
#![allow(unsafe_code)]

use std::io;
use std::os::windows::ffi::OsStrExt;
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
use windows_sys::Win32::System::ErrorReporting::WerAddExcludedApplication;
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
    let reports = no_reports();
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
    done.and(reports)
}

/// A program that gives up by itself (`abort`) heeds no error mode: the report is made all the same. The system keeps a list
/// of the programs of this person that it makes none for, by the name of the file.
fn no_reports() -> io::Result<()> {
    let program = std::env::current_exe()?;
    let name = program.file_name().unwrap_or_default();
    let name: Vec<u16> = name.encode_wide().chain([0]).collect();
    // SAFETY: a string that ends with zero; the list of this person alone.
    match unsafe { WerAddExcludedApplication(name.as_ptr(), 0) } {
        0.. => Ok(()),
        code => Err(io::Error::from_raw_os_error(code)),
    }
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use std::hash::{BuildHasher, RandomState};
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, GetLastError};
    use windows_sys::Win32::Security::{AdjustTokenPrivileges, TOKEN_ADJUST_PRIVILEGES};
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Memory::{
        MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, OpenProcessToken, PROCESS_CREATE_THREAD, PROCESS_DUP_HANDLE,
        PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION,
        PROCESS_SUSPEND_RESUME, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, PROCESS_VM_OPERATION,
        PROCESS_VM_READ, PROCESS_VM_WRITE,
    };

    use super::*;
    use crate::{Secret, Vault};

    const ALONE: &str = "MSGR_GUARD_TEST";
    const WRITE_DAC: u32 = 0x4_0000;

    fn random() -> [u8; LEN] {
        let mut key = [0; LEN];
        key.chunks_mut(8).for_each(|part| {
            part.copy_from_slice(&RandomState::new().hash_one(0).to_ne_bytes());
        });
        key
    }

    /// The same bytes otherwise, or the search would find what it compares with.
    fn mask(key: &[u8; LEN]) -> [u8; LEN] {
        key.map(|b| b ^ 0x5a)
    }

    /// How many times the key lies in the whole memory of this process, which is what a full dump takes.
    fn found(masked: &[u8; LEN]) -> usize {
        let (mut at, mut times) = (0_usize, 0);
        loop {
            // SAFETY: a structure of numbers, and the system fills it.
            let mut area: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            let size = size_of::<MEMORY_BASIC_INFORMATION>();
            // SAFETY: only asks what lies there.
            if unsafe { VirtualQuery(at as *const _, &raw mut area, size) } == 0 {
                assert!(at as u64 > 0x7f00_0000_0000, "the search ended too early: {at:x}");
                return times;
            }
            at = area.BaseAddress as usize + area.RegionSize;
            if area.State != MEM_COMMIT || area.Protect & (PAGE_NOACCESS | PAGE_GUARD) != 0 {
                continue;
            }
            let (mut piece, mut len) = (vec![0_u8; area.RegionSize], 0);
            // SAFETY: the place for the copy is as long as is said; what cannot be read is refused.
            let read = unsafe {
                ReadProcessMemory(
                    GetCurrentProcess(),
                    area.BaseAddress,
                    piece.as_mut_ptr().cast(),
                    piece.len(),
                    &raw mut len,
                )
            };
            assert!(read != 0 && len == piece.len(), "{:x} was not searched", area.Protect);
            let here = piece.windows(LEN);
            times += here.filter(|w| w.iter().zip(masked).all(|(a, b)| a ^ 0x5a == *b)).count();
            piece.zeroize();
        }
    }

    /// The process that is protected.
    fn alone() {
        crate::harden();
        let mut masked = [0; LEN];
        let fill = |out: &mut [u8; LEN]| {
            let mut key = random();
            (*out, masked) = (key, mask(&key));
            key.zeroize();
            Ok::<_, ()>(())
        };
        let vault = Vault::new(fill).unwrap();
        for _ in 0..100 {
            assert!(vault.with(|key| mask(key) == masked));
        }
        assert!(vault.0.sealed);
        assert_eq!(found(&masked), 0, "the key lies in ordinary memory");
        // A search that does not find this one proves nothing.
        let other = Box::new(random());
        assert!(found(&mask(&other)) > 0, "the search is blind");
        println!("\nready");
        std::io::stdin().read_line(&mut String::new()).unwrap();
    }

    /// An ordinary program has no right to debug others; an administrator's console may have turned it on.
    fn give_up_privileges() {
        let mut token = null_mut();
        // SAFETY: our own token, and a place for its handle.
        unsafe {
            OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &raw mut token);
            assert_ne!(AdjustTokenPrivileges(token, 1, null(), 0, null_mut(), null_mut()), 0);
            CloseHandle(token);
        }
    }

    fn opens(id: u32, rights: u32) -> bool {
        // SAFETY: takes only numbers; the handle is closed at once.
        unsafe {
            let handle = OpenProcess(rights, 0, id);
            if handle.is_null() {
                assert_eq!(GetLastError(), ERROR_ACCESS_DENIED);
                return false;
            }
            CloseHandle(handle);
            true
        }
    }

    #[test]
    fn other_programs_are_refused_and_a_dump_holds_no_key() {
        if std::env::var_os(ALONE).is_some() {
            return alone();
        }
        give_up_privileges();
        let name = "system::tests::other_programs_are_refused_and_a_dump_holds_no_key";
        let mut guarded = Command::new(std::env::current_exe().unwrap());
        guarded.args([name, "--exact", "--nocapture"]).env(ALONE, "1").stdin(Stdio::piped());
        let mut guarded = guarded.stdout(Stdio::piped()).spawn().unwrap();
        let mut lines = BufReader::new(guarded.stdout.take().unwrap()).lines();
        assert!(lines.any(|line| line.unwrap() == "ready"), "it ended before it was ready");
        let id = guarded.id();
        for rights in [
            PROCESS_VM_READ,
            PROCESS_VM_WRITE,
            PROCESS_VM_OPERATION,
            PROCESS_CREATE_THREAD,
            PROCESS_DUP_HANDLE,
            PROCESS_QUERY_INFORMATION,
            PROCESS_SET_INFORMATION,
            PROCESS_SUSPEND_RESUME,
            WRITE_DAC,
        ] {
            assert!(!opens(id, rights), "{rights:x} is given");
            // To ourselves, who are not protected, all of it is open: the refusal is not about something else.
            assert!(opens(std::process::id(), rights), "{rights:x} is refused to everybody");
        }
        for rights in [PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE] {
            assert!(opens(id, rights), "{rights:x} is refused");
        }
        guarded.stdin.take().unwrap().write_all(b"\n").unwrap();
        assert!(guarded.wait().unwrap().success());
    }
}
