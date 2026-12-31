//! Our font for the emoji of this program alone: nothing is installed into the system. Pango asks fontconfig for the family
//! "emoji" and takes no other word for it, so fontconfig is told what that means here.
#![allow(unsafe_code)]

use std::ffi::{CString, c_char, c_int, c_void};
use std::path::Path;

/// "emoji" is our font first, and after it whatever the system has.
const RULE: &std::ffi::CStr = c"<?xml version=\"1.0\"?><fontconfig><match target=\"pattern\">\
    <test name=\"family\"><string>emoji</string></test>\
    <edit name=\"family\" mode=\"prepend\" binding=\"strong\"><string>Pwnger Emoji</string></edit>\
    </match></fontconfig>";

#[link(name = "fontconfig")]
unsafe extern "C" {
    fn FcConfigGetCurrent() -> *mut c_void;
    fn FcConfigAppFontAddFile(config: *mut c_void, file: *const c_char) -> c_int;
    fn FcConfigParseAndLoadFromMemory(
        config: *mut c_void,
        text: *const c_char,
        complain: c_int,
    ) -> c_int;
}

/// Before the first text is drawn. `false`: the emoji stay those of the system.
pub fn take(file: &Path) -> bool {
    let Ok(name) = CString::new(file.as_os_str().as_encoded_bytes()) else { return false };
    if !file.is_file() {
        return false;
    }
    // Safety: fontconfig keeps the current configuration as long as the program runs, and both texts end with a zero and outlive
    // the calls, which copy what they need.
    unsafe {
        let current = FcConfigGetCurrent();
        !current.is_null()
            && FcConfigAppFontAddFile(current, name.as_ptr()) != 0
            && FcConfigParseAndLoadFromMemory(current, RULE.as_ptr(), 0) != 0
    }
}
