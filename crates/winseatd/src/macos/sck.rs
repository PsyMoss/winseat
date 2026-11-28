//! Window screenshots with ScreenCaptureKit (macOS 14+). Unlike `screencapture -l`, this also
//! captures windows of background (not frontmost) apps, without raising or focusing them.
//!
//! SCShareableContent (all windows, off-screen too) → the SCWindow with our window id (else the
//! app's largest window) → SCContentFilter(desktopIndependentWindow:) → SCStreamConfiguration
//! (window size × backing scale, no cursor, no shadow) → SCScreenshotManager → CGImage → RGB.
//!
//! Objective-C is called by hand (`objc_msgSend` cast to the exact signature, and a block
//! literal built by hand with the Blocks ABI), so no objc2 crates and no Cargo.lock change. The
//! framework is opened with dlopen at first use: winseatd still starts where it is missing.

#![allow(non_upper_case_globals)]

use std::ffi::{CStr, c_char, c_void};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::Duration;

use anyhow::Result;

use super::sys::{self, CGPoint, CGRect, CGSize, Window};
use crate::capture::RgbImage;
use crate::error::{Code, coded};

type Id = *mut c_void;
type Sel = *const c_void;

/// How long to wait for each ScreenCaptureKit completion handler.
const TIMEOUT: Duration = Duration::from_secs(5);
/// SCStreamErrorUserDeclined (no Screen Recording permission).
const ERR_USER_DECLINED: isize = -3801;
const SCK_PATH: &CStr = c"/System/Library/Frameworks/ScreenCaptureKit.framework/ScreenCaptureKit";

/// CGBitmapInfo: kCGImageAlphaNoneSkipLast | kCGBitmapByteOrder32Big = bytes R, G, B, unused.
const RGBX: u32 = 5 | (4 << 12);
/// Larger sides are refused (a broken size would otherwise allocate gigabytes).
const MAX_SIDE: usize = 1 << 15;

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Sel;
    fn objc_msgSend();
    fn objc_retain(obj: Id) -> Id;
    fn objc_release(obj: Id);
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}

// libSystem (Blocks runtime): the class of a block literal that lives on the stack.
unsafe extern "C" {
    safe static _NSConcreteStackBlock: [*const c_void; 32];
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRetain(cf: *const c_void) -> *const c_void;
    fn CFRelease(cf: *const c_void);
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGImageGetWidth(image: *const c_void) -> usize;
    fn CGImageGetHeight(image: *const c_void) -> usize;
    fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: *mut c_void,
        bitmap_info: u32,
    ) -> *mut c_void;
    fn CGContextDrawImage(ctx: *mut c_void, rect: CGRect, image: *const c_void);
}

/// `msg!(obj, c"selector:", arg => Type, …; -> Ret)`: objc_msgSend cast to that exact signature
/// (required on arm64). Use inside `unsafe`. No method here returns a struct, so plain
/// objc_msgSend is right on x86_64 too.
macro_rules! msg {
    ($obj:expr, $sel:expr $(, $arg:expr => $t:ty)* ; -> $ret:ty) => {{
        let f = std::mem::transmute::<unsafe extern "C" fn(), unsafe extern "C" fn(Id, Sel $(, $t)*) -> $ret>(objc_msgSend);
        f($obj, sel_registerName(CStr::as_ptr($sel)) $(, $arg)*)
    }};
}

fn unsupported() -> anyhow::Error {
    coded(Code::Unsupported, "screenshots need ScreenCaptureKit's SCScreenshotManager (macOS 14 or later)")
}

/// A ScreenCaptureKit class (the framework is loaded once, on first use).
fn class(name: &CStr) -> Result<Id> {
    static LOADED: OnceLock<bool> = OnceLock::new();
    let loaded = *LOADED.get_or_init(|| {
        // SAFETY: a system framework path; the handle is kept for the life of the process.
        !unsafe { libc::dlopen(SCK_PATH.as_ptr(), libc::RTLD_LAZY) }.is_null()
    });
    if !loaded {
        return Err(unsupported());
    }
    // SAFETY: a NUL-terminated class name.
    let c = unsafe { objc_getClass(name.as_ptr()) };
    if c.is_null() { Err(unsupported()) } else { Ok(c) }
}

/// Does `obj` implement `sel`?
fn responds(obj: Id, sel: &CStr) -> bool {
    // SAFETY: obj is a live object; respondsToSelector: takes a SEL and returns BOOL.
    let yes = unsafe { msg!(obj, c"respondsToSelector:", sel_registerName(sel.as_ptr()) => Sel; -> u8) };
    yes != 0
}

/// One reference to an Objective-C object (`cf` = false) or a CF object such as a CGImage,
/// released on drop.
struct Owned {
    ptr: Id,
    cf: bool,
}

// SAFETY: the objects passed between threads here (SCShareableContent, CGImage) are immutable
// results; we only hand our reference over a channel.
unsafe impl Send for Owned {}

impl Owned {
    /// Take our own reference to a live object (+0, e.g. a completion handler argument).
    /// SAFETY: `ptr` is a live, non-null object of the given kind.
    unsafe fn retain(ptr: Id, cf: bool) -> Owned {
        unsafe {
            if cf {
                CFRetain(ptr);
            } else {
                objc_retain(ptr);
            }
        }
        Owned { ptr, cf }
    }

    /// Own a +1 object (alloc/init result); null = `what` could not be created.
    fn adopt(ptr: Id, what: &str) -> Result<Owned> {
        if ptr.is_null() {
            return Err(coded(Code::Internal, format!("cannot create {what}")));
        }
        Ok(Owned { ptr, cf: false })
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: we own exactly one reference.
        unsafe {
            if self.cf {
                CFRelease(self.ptr);
            } else {
                objc_release(self.ptr);
            }
        }
    }
}

/// An autorelease pool for objects ScreenCaptureKit autoreleases on our thread.
struct Pool(*mut c_void);

impl Pool {
    fn new() -> Pool {
        // SAFETY: pushed and popped on the same thread (Pool is not Send).
        Pool(unsafe { objc_autoreleasePoolPush() })
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        // SAFETY: the token from the matching push, same thread.
        unsafe { objc_autoreleasePoolPop(self.0) };
    }
}

// ---------------------------------------------------------------------------------------------
// Completion handler block: `^(id result, NSError *error)`.

/// The result, or (NSError code, description).
type Reply = std::result::Result<Owned, (isize, String)>;

/// Shared by the stack block and its heap copies (Arc counted through copy/dispose).
struct Slot {
    tx: Mutex<Option<mpsc::Sender<Reply>>>,
    /// The result is a CF object (CGImage), not an Objective-C one.
    cf: bool,
}

#[repr(C)]
struct Descriptor {
    reserved: usize,
    size: usize,
    copy: unsafe extern "C" fn(*mut Block, *const Block),
    dispose: unsafe extern "C" fn(*const Block),
    signature: *const c_char,
}

// SAFETY: immutable; the pointer is to a static C string.
unsafe impl Sync for Descriptor {}

/// Block literal layout (Blocks ABI) with one captured field.
#[repr(C)]
struct Block {
    isa: *const c_void,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(*mut Block, Id, Id),
    descriptor: *const Descriptor,
    slot: *const Slot,
}

const BLOCK_HAS_COPY_DISPOSE: i32 = 1 << 25;
const BLOCK_HAS_SIGNATURE: i32 = 1 << 30;

static DESCRIPTOR: Descriptor = Descriptor {
    reserved: 0,
    size: std::mem::size_of::<Block>(),
    copy: block_copy,
    dispose: block_dispose,
    signature: c"v24@?0@8@16".as_ptr(),
};

/// Block_copy copied the bytes (the slot pointer too): the copy owns one more reference.
unsafe extern "C" fn block_copy(_dst: *mut Block, src: *const Block) {
    // SAFETY: src is a live block whose slot came from Arc::into_raw.
    unsafe { Arc::increment_strong_count((*src).slot) };
}

unsafe extern "C" fn block_dispose(b: *const Block) {
    // SAFETY: the reference taken in block_copy.
    unsafe { Arc::decrement_strong_count((*b).slot) };
}

unsafe extern "C" fn block_invoke(b: *mut Block, result: Id, error: Id) {
    // SAFETY: b is our block (stack or copy); the slot lives while the block does.
    let slot = unsafe { &*(*b).slot };
    let reply = if result.is_null() {
        // SAFETY: error is null or an NSError.
        Err(unsafe { error_info(error) })
    } else {
        // SAFETY: a live result object, borrowed for the duration of the call.
        Ok(unsafe { Owned::retain(result, slot.cf) })
    };
    // Never panic across the C boundary: a poisoned lock just drops the reply.
    let tx = slot.tx.lock().ok().and_then(|mut t| t.take());
    if let Some(tx) = tx {
        // The receiver may have timed out; the reply (and our reference) is then dropped.
        let _ = tx.send(reply);
    }
}

/// SAFETY: `error` is null or a live NSError.
unsafe fn error_info(error: Id) -> (isize, String) {
    if error.is_null() {
        return (0, "no result and no error".into());
    }
    unsafe {
        let code = msg!(error, c"code"; -> isize);
        let desc = msg!(error, c"localizedDescription"; -> Id);
        let text = if desc.is_null() { std::ptr::null() } else { msg!(desc, c"UTF8String"; -> *const c_char) };
        let text = if text.is_null() { String::new() } else { CStr::from_ptr(text).to_string_lossy().into_owned() };
        (code, text)
    }
}

/// Call an async API with a completion block (`start` gets the block) and wait up to 5 s.
fn call_async(what: &str, cf: bool, start: impl FnOnce(*mut Block)) -> Result<Owned> {
    let (tx, rx) = mpsc::channel();
    let slot = Arc::into_raw(Arc::new(Slot { tx: Mutex::new(Some(tx)), cf }));
    let mut block = Block {
        isa: (&raw const _NSConcreteStackBlock).cast(),
        flags: BLOCK_HAS_COPY_DISPOSE | BLOCK_HAS_SIGNATURE,
        reserved: 0,
        invoke: block_invoke,
        descriptor: &DESCRIPTOR,
        slot,
    };
    start(&raw mut block);
    // The stack block's own reference; heap copies hold theirs until disposed.
    // SAFETY: from Arc::into_raw above, released once.
    drop(unsafe { Arc::from_raw(slot) });
    match rx.recv_timeout(TIMEOUT) {
        Ok(Ok(obj)) => Ok(obj),
        Ok(Err((code, text))) if code == ERR_USER_DECLINED => Err(coded(
            Code::Permission,
            format!("{what}: the Screen Recording permission is missing ({text})"),
        )),
        Ok(Err((code, text))) => Err(coded(Code::Internal, format!("{what} failed (error {code}): {text}"))),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            Err(coded(Code::Timeout, format!("{what} did not answer within {} s", TIMEOUT.as_secs())))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err(coded(Code::Internal, format!("{what} dropped its completion handler without calling it")))
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Capture

/// Screenshot of window `w` (pixels, Retina scale) and the window actually captured: `w`, or —
/// when ScreenCaptureKit does not offer `w` — the same app's largest window, after `recheck`
/// (identity + deny-list) passes again for it.
pub fn capture(w: &Window, recheck: &dyn Fn() -> Result<()>) -> Result<(RgbImage, Window)> {
    let content_class = class(c"SCShareableContent")?;
    let filter_class = class(c"SCContentFilter")?;
    let config_class = class(c"SCStreamConfiguration")?;
    let manager = class(c"SCScreenshotManager")?;
    let _pool = Pool::new();

    // Off-screen windows too: a window on another Space or behind others is still offered.
    let content = call_async("SCShareableContent", false, |b| unsafe {
        msg!(content_class, c"getShareableContentExcludingDesktopWindows:onScreenWindowsOnly:completionHandler:",
            false => bool, false => bool, b => *mut Block; -> ())
    })?;
    let (sc_window, target) = find_window(&content, w, recheck)?;

    // SAFETY: alloc + init of a known class; sc_window is alive while `content` is.
    let filter = Owned::adopt(
        unsafe {
            let a = msg!(filter_class, c"alloc"; -> Id);
            msg!(a, c"initWithDesktopIndependentWindow:", sc_window => Id; -> Id)
        },
        "SCContentFilter",
    )?;
    let scale = if responds(filter.ptr, c"pointPixelScale") {
        // SAFETY: `float pointPixelScale` (macOS 14).
        (unsafe { msg!(filter.ptr, c"pointPixelScale"; -> f32) } as f64).max(1.0)
    } else {
        1.0
    };
    let px = |points: f64| ((points * scale).round().max(1.0) as usize).min(MAX_SIDE);

    // SAFETY: alloc + init of a known class.
    let config = Owned::adopt(
        unsafe {
            let a = msg!(config_class, c"alloc"; -> Id);
            msg!(a, c"init"; -> Id)
        },
        "SCStreamConfiguration",
    )?;
    // SAFETY: setters of SCStreamConfiguration with their declared types (size_t, BOOL).
    unsafe {
        msg!(config.ptr, c"setWidth:", px(target.width) => usize; -> ());
        msg!(config.ptr, c"setHeight:", px(target.height) => usize; -> ());
        msg!(config.ptr, c"setShowsCursor:", false => bool; -> ());
    }
    if responds(config.ptr, c"setIgnoreShadowsSingleWindow:") {
        // SAFETY: BOOL setter (macOS 14); the picture must be the window only, no shadow margin.
        unsafe { msg!(config.ptr, c"setIgnoreShadowsSingleWindow:", true => bool; -> ()) };
    }

    let image = call_async("SCScreenshotManager", true, |b| unsafe {
        msg!(manager, c"captureImageWithFilter:configuration:completionHandler:",
            filter.ptr => Id, config.ptr => Id, b => *mut Block; -> ())
    })?;
    // SAFETY: a live CGImage we hold a reference to.
    let rgb = unsafe { to_rgb(image.ptr) }?;
    Ok((rgb, target))
}

/// The SCWindow for `w` (borrowed from `content`) and its CG window info.
fn find_window(content: &Owned, w: &Window, recheck: &dyn Fn() -> Result<()>) -> Result<(Id, Window)> {
    let mut same_app = Vec::new();
    // SAFETY: SCShareableContent.windows is an NSArray of SCWindow; getters with their declared
    // types (CGWindowID = u32, pid_t = i32).
    unsafe {
        let list = msg!(content.ptr, c"windows"; -> Id);
        let n = if list.is_null() { 0 } else { msg!(list, c"count"; -> usize) };
        for i in 0..n {
            let sw = msg!(list, c"objectAtIndex:", i => usize; -> Id);
            if sw.is_null() {
                continue;
            }
            let id = msg!(sw, c"windowID"; -> u32);
            if id == w.id {
                return Ok((sw, w.clone()));
            }
            let app = msg!(sw, c"owningApplication"; -> Id);
            if !app.is_null() && i64::from(msg!(app, c"processID"; -> i32)) == i64::from(w.pid) {
                same_app.push((sw, id));
            }
        }
    }
    // Our window is not offered: the app's largest normal window instead (a new pick).
    let best = same_app
        .into_iter()
        .filter_map(|(sw, id)| sys::window(id).filter(|cw| cw.pid == w.pid).map(|cw| (sw, cw)))
        .max_by_key(|(_, cw)| (cw.visible(), cw.area()));
    match best {
        Some(b) => {
            recheck()?;
            Ok(b)
        }
        None => Err(coded(
            Code::NoWindow,
            format!("ScreenCaptureKit offers no window of process {} (window {} is gone?)", w.pid, w.id),
        )),
    }
}

/// CGImage → 8-bit RGB, drawn into a bitmap context (any source format, alpha dropped).
/// SAFETY: `image` is a live CGImage.
unsafe fn to_rgb(image: Id) -> Result<RgbImage> {
    let (w, h) = unsafe { (CGImageGetWidth(image), CGImageGetHeight(image)) };
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return Err(coded(Code::Internal, format!("ScreenCaptureKit returned a {w}x{h} image")));
    }
    let mut rgbx = vec![0u8; w * h * 4];
    // SAFETY: the context draws into `rgbx` (w*h*4 bytes, rows of w*4) and is released before
    // rgbx is read; the color space is released after the context took its own reference.
    unsafe {
        let space = CGColorSpaceCreateDeviceRGB();
        if space.is_null() {
            return Err(coded(Code::Internal, "cannot create an RGB color space"));
        }
        let ctx = CGBitmapContextCreate(rgbx.as_mut_ptr().cast(), w, h, 8, w * 4, space, RGBX);
        CFRelease(space);
        if ctx.is_null() {
            return Err(coded(Code::Internal, "cannot create a bitmap context"));
        }
        let rect = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: w as f64, height: h as f64 } };
        CGContextDrawImage(ctx, rect, image);
        CFRelease(ctx);
    }
    let data = rgbx.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
    Ok(RgbImage { width: w as u32, height: h as u32, data })
}
