//! The few CoreFoundation / CoreGraphics / ApplicationServices / libproc calls the macOS backend
//! needs, declared by hand (no objc2/core-graphics crates: nothing new in Cargo.lock), with
//! small safe wrappers. Only plain C APIs here; the Objective-C calls for screenshots are in
//! `sck.rs`.

#![allow(non_upper_case_globals, non_snake_case)]

use std::ffi::c_void;

use anyhow::Result;

use crate::error::{Code, coded};

type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFIndex = isize;
type CFTypeID = usize;
/// MacTypes `Boolean` (unsigned char), not C `bool`.
type Boolean = u8;
type CGEventRef = *mut c_void;
type CGEventSourceRef = *mut c_void;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CGPoint {
    pub x: f64,
    pub y: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CGSize {
    pub width: f64,
    pub height: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CGRect {
    pub origin: CGPoint,
    pub size: CGSize,
}

#[repr(C)]
struct CFRange {
    location: CFIndex,
    length: CFIndex,
}

/// kCFNumberSInt64Type / kCFNumberFloat64Type.
const CF_NUMBER_SINT64: CFIndex = 4;
const CF_NUMBER_FLOAT64: CFIndex = 6;

/// CGWindowListOption bits.
const LIST_ALL: u32 = 0;
const LIST_INCLUDING_WINDOW: u32 = 1 << 3;
const LIST_EXCLUDE_DESKTOP: u32 = 1 << 4;

/// CGEventType values.
pub const EV_LEFT_DOWN: u32 = 1;
pub const EV_LEFT_UP: u32 = 2;
pub const EV_RIGHT_DOWN: u32 = 3;
pub const EV_RIGHT_UP: u32 = 4;
pub const EV_MOVED: u32 = 5;
pub const EV_LEFT_DRAGGED: u32 = 6;
pub const EV_RIGHT_DRAGGED: u32 = 7;
pub const EV_FLAGS_CHANGED: u32 = 12;
pub const EV_OTHER_DOWN: u32 = 25;
pub const EV_OTHER_UP: u32 = 26;
pub const EV_OTHER_DRAGGED: u32 = 27;

/// CGEventField values.
pub const FIELD_CLICK_STATE: u32 = 1;
pub const FIELD_WINDOW_UNDER_POINTER: u32 = 91;
pub const FIELD_WINDOW_THAT_CAN_HANDLE: u32 = 92;

/// kCGScrollEventUnitLine.
const SCROLL_UNIT_LINE: u32 = 1;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
    fn CFStringGetTypeID() -> CFTypeID;
    fn CFNumberGetTypeID() -> CFTypeID;
    fn CFBooleanGetTypeID() -> CFTypeID;
    fn CFDictionaryGetTypeID() -> CFTypeID;
    fn CFArrayGetCount(array: CFTypeRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(array: CFTypeRef, idx: CFIndex) -> CFTypeRef;
    fn CFDictionaryGetValue(dict: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    fn CFStringGetLength(s: CFStringRef) -> CFIndex;
    fn CFStringGetCharacters(s: CFStringRef, range: CFRange, buffer: *mut u16);
    fn CFNumberGetValue(number: CFTypeRef, the_type: CFIndex, value: *mut c_void) -> Boolean;
    fn CFBooleanGetValue(b: CFTypeRef) -> Boolean;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    static kCGWindowNumber: CFStringRef;
    static kCGWindowOwnerPID: CFStringRef;
    static kCGWindowName: CFStringRef;
    static kCGWindowOwnerName: CFStringRef;
    static kCGWindowBounds: CFStringRef;
    static kCGWindowLayer: CFStringRef;
    static kCGWindowIsOnscreen: CFStringRef;
    static kCGWindowAlpha: CFStringRef;

    fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> CFTypeRef;
    fn CGRectMakeWithDictionaryRepresentation(dict: CFTypeRef, rect: *mut CGRect) -> bool;
    fn CGPreflightScreenCaptureAccess() -> bool;

    fn CGEventCreateKeyboardEvent(source: CGEventSourceRef, keycode: u16, key_down: bool) -> CGEventRef;
    fn CGEventCreateMouseEvent(source: CGEventSourceRef, kind: u32, at: CGPoint, button: u32) -> CGEventRef;
    fn CGEventCreateScrollWheelEvent2(
        source: CGEventSourceRef,
        units: u32,
        wheel_count: u32,
        wheel1: i32,
        wheel2: i32,
        wheel3: i32,
    ) -> CGEventRef;
    fn CGEventKeyboardSetUnicodeString(event: CGEventRef, length: libc::c_ulong, chars: *const u16);
    fn CGEventSetFlags(event: CGEventRef, flags: u64);
    fn CGEventSetType(event: CGEventRef, kind: u32);
    fn CGEventSetLocation(event: CGEventRef, at: CGPoint);
    fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    fn CGEventPostToPid(pid: libc::pid_t, event: CGEventRef);
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> Boolean;
}

unsafe extern "C" {
    fn proc_listallpids(buffer: *mut c_void, buffersize: libc::c_int) -> libc::c_int;
}

/// An owned CF object (released on drop).
struct Cf(CFTypeRef);

impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: we own one reference (a Copy/Create call returned it).
            unsafe { CFRelease(self.0) };
        }
    }
}

/// Does winseatd (its responsible app) have the Accessibility permission (needed to post input)?
pub fn accessibility() -> bool {
    // SAFETY: no arguments; reads the TCC state.
    unsafe { AXIsProcessTrusted() != 0 }
}

/// Does winseatd (its responsible app) have the Screen Recording permission? Never prompts.
pub fn screen_recording() -> bool {
    // SAFETY: no arguments; reads the TCC state.
    unsafe { CGPreflightScreenCaptureAccess() }
}

/// Pids of every process (libproc), empty on failure.
pub fn all_pids() -> Vec<u32> {
    // SAFETY: a null buffer asks for the count only.
    let n = unsafe { proc_listallpids(std::ptr::null_mut(), 0) };
    if n <= 0 {
        return Vec::new();
    }
    let cap = n as usize + 64;
    let mut buf: Vec<libc::pid_t> = vec![0; cap];
    let bytes = (cap * std::mem::size_of::<libc::pid_t>()) as libc::c_int;
    // SAFETY: buf holds `cap` pids = `bytes` bytes.
    let got = unsafe { proc_listallpids(buf.as_mut_ptr().cast(), bytes) };
    if got <= 0 {
        return Vec::new();
    }
    buf.truncate((got as usize).min(cap));
    buf.into_iter().filter(|p| *p > 0).map(|p| p as u32).collect()
}

/// What makes a process "the same one" beyond its pid: start time and executable. A pid reused
/// by a new process gets a different start time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// pbi_start_tvsec, pbi_start_tvusec.
    pub start: (u64, u64),
    pub exe: String,
}

/// The identity of `pid` (proc_pidinfo PROC_PIDTBSDINFO + proc_pidpath); None when the process
/// is gone or cannot be queried.
pub fn identity(pid: u32) -> Option<Identity> {
    let p = libc::c_int::try_from(pid).ok().filter(|p| *p > 0)?;
    // SAFETY: proc_bsdinfo is plain data; all-zero is a valid value.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: info is a writable proc_bsdinfo of `size` bytes.
    let n = unsafe { libc::proc_pidinfo(p, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    if n != size || info.pbi_pid != pid {
        return None;
    }
    let exe = crate::winutil::process_exe(pid)?;
    Some(Identity { start: (info.pbi_start_tvsec, info.pbi_start_tvusec), exe })
}

// ---------------------------------------------------------------------------------------------
// CF value readers. Each checks the type first (a wrong type gives None, never a crash).

/// SAFETY (all): `v` is null or a valid CF object borrowed from a live container.
unsafe fn is_type(v: CFTypeRef, id: CFTypeID) -> bool {
    !v.is_null() && unsafe { CFGetTypeID(v) } == id
}

unsafe fn cf_string(v: CFTypeRef) -> Option<String> {
    unsafe {
        if !is_type(v, CFStringGetTypeID()) {
            return None;
        }
        let len = CFStringGetLength(v);
        if len <= 0 {
            return Some(String::new());
        }
        let mut buf = vec![0u16; len as usize];
        CFStringGetCharacters(v, CFRange { location: 0, length: len }, buf.as_mut_ptr());
        Some(String::from_utf16_lossy(&buf))
    }
}

unsafe fn cf_i64(v: CFTypeRef) -> Option<i64> {
    unsafe {
        if !is_type(v, CFNumberGetTypeID()) {
            return None;
        }
        let mut out: i64 = 0;
        (CFNumberGetValue(v, CF_NUMBER_SINT64, (&mut out as *mut i64).cast()) != 0).then_some(out)
    }
}

unsafe fn cf_f64(v: CFTypeRef) -> Option<f64> {
    unsafe {
        if !is_type(v, CFNumberGetTypeID()) {
            return None;
        }
        let mut out: f64 = 0.0;
        (CFNumberGetValue(v, CF_NUMBER_FLOAT64, (&mut out as *mut f64).cast()) != 0).then_some(out)
    }
}

unsafe fn cf_bool(v: CFTypeRef) -> Option<bool> {
    unsafe {
        if !is_type(v, CFBooleanGetTypeID()) {
            return None;
        }
        Some(CFBooleanGetValue(v) != 0)
    }
}

// ---------------------------------------------------------------------------------------------
// Windows

/// One normal (layer 0) window from the window server. Bounds are global points: origin at
/// the top-left of the main display, y down (the same space as mouse event locations).
#[derive(Debug, Clone)]
pub struct Window {
    pub id: u32,
    pub pid: u32,
    /// Empty without the Screen Recording permission (the window server hides titles then).
    pub title: String,
    /// The owning app's (localized) name.
    pub owner: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub on_screen: bool,
    pub alpha: f64,
}

impl Window {
    /// Visible right now (on the current Space, not minimized, not transparent).
    pub fn visible(&self) -> bool {
        self.on_screen && self.alpha > 0.0
    }

    pub fn area(&self) -> i64 {
        (self.width * self.height) as i64
    }
}

/// SAFETY: `d` is a valid CFDictionary from a window list.
unsafe fn window_from_dict(d: CFTypeRef) -> Option<Window> {
    unsafe {
        if !is_type(d, CFDictionaryGetTypeID()) {
            return None;
        }
        let get = |k: CFStringRef| CFDictionaryGetValue(d, k);
        if cf_i64(get(kCGWindowLayer))? != 0 {
            return None;
        }
        let id = u32::try_from(cf_i64(get(kCGWindowNumber))?).ok()?;
        let pid = u32::try_from(cf_i64(get(kCGWindowOwnerPID))?).ok()?;
        let bounds = get(kCGWindowBounds);
        if !is_type(bounds, CFDictionaryGetTypeID()) {
            return None;
        }
        let mut r = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: 0.0, height: 0.0 } };
        if !CGRectMakeWithDictionaryRepresentation(bounds, &mut r) || r.size.width < 1.0 || r.size.height < 1.0 {
            return None;
        }
        Some(Window {
            id,
            pid,
            title: cf_string(get(kCGWindowName)).unwrap_or_default(),
            owner: cf_string(get(kCGWindowOwnerName)).unwrap_or_default(),
            x: r.origin.x,
            y: r.origin.y,
            width: r.size.width,
            height: r.size.height,
            on_screen: cf_bool(get(kCGWindowIsOnscreen)).unwrap_or(false),
            alpha: cf_f64(get(kCGWindowAlpha)).unwrap_or(1.0),
        })
    }
}

fn window_list(option: u32, relative_to: u32) -> Vec<Window> {
    // SAFETY: Copy call → we own the array; its dictionaries live as long as it does.
    unsafe {
        let list = Cf(CGWindowListCopyWindowInfo(option, relative_to));
        if list.0.is_null() {
            return Vec::new();
        }
        let n = CFArrayGetCount(list.0);
        (0..n).filter_map(|i| window_from_dict(CFArrayGetValueAtIndex(list.0, i))).collect()
    }
}

/// Every normal window of every app (on and off screen), front to back.
pub fn windows() -> Vec<Window> {
    window_list(LIST_ALL | LIST_EXCLUDE_DESKTOP, 0)
}

/// One window by id (None when it is gone).
pub fn window(id: u32) -> Option<Window> {
    window_list(LIST_INCLUDING_WINDOW, id).into_iter().find(|w| w.id == id)
}

// ---------------------------------------------------------------------------------------------
// Events

/// An owned CGEvent. Created without an event source, so no real device state leaks in: flags
/// are always set explicitly before posting.
pub struct Event(CGEventRef);

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: we own the event (a Create call returned it); never null (see `new`).
        unsafe { CFRelease(self.0 as CFTypeRef) };
    }
}

impl Event {
    fn new(e: CGEventRef, what: &str) -> Result<Event> {
        if e.is_null() {
            return Err(coded(Code::Internal, format!("cannot create the {what} event")));
        }
        Ok(Event(e))
    }

    pub fn keyboard(keycode: u16, down: bool) -> Result<Event> {
        // SAFETY: a null source is allowed.
        Event::new(unsafe { CGEventCreateKeyboardEvent(std::ptr::null_mut(), keycode, down) }, "keyboard")
    }

    pub fn mouse(kind: u32, at: CGPoint, button: u32) -> Result<Event> {
        // SAFETY: a null source is allowed.
        Event::new(unsafe { CGEventCreateMouseEvent(std::ptr::null_mut(), kind, at, button) }, "mouse")
    }

    /// Line-based wheel event: `vertical` > 0 = up, `horizontal` > 0 = left (CoreGraphics' signs).
    pub fn scroll(vertical: i32, horizontal: i32) -> Result<Event> {
        // SAFETY: a null source is allowed; two wheels given, the third ignored.
        Event::new(
            unsafe { CGEventCreateScrollWheelEvent2(std::ptr::null_mut(), SCROLL_UNIT_LINE, 2, vertical, horizontal, 0) },
            "scroll",
        )
    }

    /// The text the event types (overrides the keyboard layout). At most 20 UTF-16 units.
    pub fn set_unicode(&self, units: &[u16]) {
        // SAFETY: units is a valid slice; CG copies it.
        unsafe { CGEventKeyboardSetUnicodeString(self.0, units.len().min(20) as libc::c_ulong, units.as_ptr()) };
    }

    pub fn set_flags(&self, flags: u64) {
        // SAFETY: valid event.
        unsafe { CGEventSetFlags(self.0, flags) };
    }

    pub fn set_type(&self, kind: u32) {
        // SAFETY: valid event.
        unsafe { CGEventSetType(self.0, kind) };
    }

    pub fn set_location(&self, at: CGPoint) {
        // SAFETY: valid event.
        unsafe { CGEventSetLocation(self.0, at) };
    }

    pub fn set_int(&self, field: u32, value: i64) {
        // SAFETY: valid event.
        unsafe { CGEventSetIntegerValueField(self.0, field, value) };
    }

    /// Deliver to one process only (never to the HID tap: the real cursor and the frontmost app
    /// are not touched).
    pub fn post(&self, pid: u32) -> Result<()> {
        let p = libc::pid_t::try_from(pid).map_err(|_| coded(Code::Internal, format!("bad pid {pid}")))?;
        // SAFETY: valid event; CG retains what it needs.
        unsafe { CGEventPostToPid(p, self.0) };
        Ok(())
    }
}
