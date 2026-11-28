//! `NSRunningApplication terminate` / `forceTerminate` for `detach {close: true}`. AppKit is
//! opened with dlopen at first use and Objective-C is called by hand (as in sck.rs), so no objc2
//! crates and no new link dependency.

use std::ffi::{CStr, c_char, c_void};
use std::sync::OnceLock;

type Id = *mut c_void;
type Sel = *const c_void;

const APPKIT_PATH: &CStr = c"/System/Library/Frameworks/AppKit.framework/AppKit";

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Sel;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

fn appkit_loaded() -> bool {
    static LOADED: OnceLock<bool> = OnceLock::new();
    // SAFETY: a system framework path; the handle is kept for the life of the process.
    *LOADED.get_or_init(|| !unsafe { libc::dlopen(APPKIT_PATH.as_ptr(), libc::RTLD_LAZY) }.is_null())
}

/// Ask the app with `pid` to quit (`terminate`), or end it at once (`forceTerminate`, `force`).
/// False when AppKit or an NSRunningApplication for the pid is missing, or the request was not
/// sent.
pub fn quit(pid: u32, force: bool) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 || !appkit_loaded() {
        return false;
    }
    let sel: &CStr = if force { c"forceTerminate" } else { c"terminate" };
    // SAFETY: objc_msgSend is cast to the exact signature of each method called
    // (+runningApplicationWithProcessIdentifier:(pid_t) -> id, -terminate / -forceTerminate ->
    // BOOL); the autoreleased NSRunningApplication lives until the pool is popped on this thread.
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let mut sent = false;
        let cls = objc_getClass(c"NSRunningApplication".as_ptr());
        if !cls.is_null() {
            let by_pid = std::mem::transmute::<unsafe extern "C" fn(), unsafe extern "C" fn(Id, Sel, libc::pid_t) -> Id>(objc_msgSend);
            let app = by_pid(cls, sel_registerName(c"runningApplicationWithProcessIdentifier:".as_ptr()), pid);
            if !app.is_null() {
                let end = std::mem::transmute::<unsafe extern "C" fn(), unsafe extern "C" fn(Id, Sel) -> u8>(objc_msgSend);
                sent = end(app, sel_registerName(sel.as_ptr())) != 0;
            }
        }
        objc_autoreleasePoolPop(pool);
        sent
    }
}
