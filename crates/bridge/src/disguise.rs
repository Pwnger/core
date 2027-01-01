//! Disguises of bridges inside the app: iOS lets no app start other programs. The library of two functions is made and linked by
//! the iOS client: `lyrebird` of the Tor Project.
#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_longlong, c_void};

use msgr_net::tor::{Inside, disguise_inside};

unsafe extern "C" {
    fn disguise_open(names: *const c_char, number: *mut c_longlong) -> *mut c_char;
    fn disguise_close(number: c_longlong);
    fn free(text: *mut c_void);
}

pub fn take() {
    disguise_inside(Inside { open, close });
}

fn open(names: &str) -> (i64, String) {
    let (names, mut number) = (CString::new(names).unwrap_or_default(), 0);
    // SAFETY: the library reads a text that ends with a zero and writes one number, both ours and alive until it returns. It
    // gives a text of its own, made by `malloc`, which nobody else frees.
    let doors = unsafe {
        let text = disguise_open(names.as_ptr(), &raw mut number);
        let doors = CStr::from_ptr(text).to_string_lossy().into_owned();
        free(text.cast());
        doors
    };
    (number, doors)
}

fn close(number: i64) {
    // SAFETY: takes a number, and a strange one does nothing.
    unsafe { disguise_close(number) };
}
