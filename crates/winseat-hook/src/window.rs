//! Game window: discovery, window-proc subclassing (fake activation, swallow real input in bot
//! mode, auto-mode hand-over), the focus hooks GetForegroundWindow / GetActiveWindow / GetFocus
//! and the anti-focus-stealing hooks.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering};

use winseat_proto::Mode;
use windows_sys::Win32::Foundation::{HMODULE, HWND, RECT};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcA, CallWindowProcW, DefWindowProcA, DefWindowProcW, EnumWindows,
    GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsWindow, IsWindowUnicode,
    IsWindowVisible, SetForegroundWindow, WNDPROC,
};

use crate::hooks::{self, guard, orig};
use crate::state;

// --- focus hooks -------------------------------------------------------------------------------

static GET_FOREGROUND_WINDOW: AtomicUsize = AtomicUsize::new(0);
static GET_ACTIVE_WINDOW: AtomicUsize = AtomicUsize::new(0);
static GET_FOCUS: AtomicUsize = AtomicUsize::new(0);
static SET_FOREGROUND_WINDOW: AtomicUsize = AtomicUsize::new(0);
static BRING_WINDOW_TO_TOP: AtomicUsize = AtomicUsize::new(0);
static SWITCH_TO_THIS_WINDOW: AtomicUsize = AtomicUsize::new(0);
static SHOW_WINDOW: AtomicUsize = AtomicUsize::new(0);
static SET_WINDOW_POS: AtomicUsize = AtomicUsize::new(0);
/// Blocked activation attempts (the first few are logged).
static BLOCKED: AtomicUsize = AtomicUsize::new(0);

type HwndFn = unsafe extern "system" fn() -> HWND;

pub unsafe fn install_focus_hooks(user32: HMODULE) {
    unsafe {
        hooks::install_exports(user32, &[
            ("GetForegroundWindow", hk_get_foreground_window as *const (), &GET_FOREGROUND_WINDOW),
            ("GetActiveWindow", hk_get_active_window as *const (), &GET_ACTIVE_WINDOW),
            ("GetFocus", hk_get_focus as *const (), &GET_FOCUS),
            // While the agent drives the app, it must never take the person's foreground.
            ("SetForegroundWindow", hk_set_foreground_window as *const (), &SET_FOREGROUND_WINDOW),
            ("BringWindowToTop", hk_bring_window_to_top as *const (), &BRING_WINDOW_TO_TOP),
            ("SwitchToThisWindow", hk_switch_to_this_window as *const (), &SWITCH_TO_THIS_WINDOW),
            ("ShowWindow", hk_show_window as *const (), &SHOW_WINDOW),
            ("SetWindowPos", hk_set_window_pos as *const (), &SET_WINDOW_POS),
        ]);
    }
}

fn blocked(what: &str) {
    if BLOCKED.fetch_add(1, Ordering::Relaxed) < 20 {
        log::info!("focus: blocked {what} (agent mode)");
    }
}

type HwndBoolFn = unsafe extern "system" fn(HWND) -> i32;
type SwitchFn = unsafe extern "system" fn(HWND, i32);
type ShowFn = unsafe extern "system" fn(HWND, i32) -> i32;
type PosFn = unsafe extern "system" fn(HWND, HWND, i32, i32, i32, i32, u32) -> i32;

/// SetForegroundWindow / BringWindowToTop: report success without activating in agent mode.
fn block_activation(slot: &AtomicUsize, h: HWND, what: &str) -> i32 {
    let real = move || unsafe { orig::<HwndBoolFn>(slot)(h) };
    guard(real, move || {
        if state::agent_mode_active() {
            blocked(what);
            return 1;
        }
        real()
    })
}

extern "system" fn hk_set_foreground_window(h: HWND) -> i32 {
    block_activation(&SET_FOREGROUND_WINDOW, h, "SetForegroundWindow")
}

extern "system" fn hk_bring_window_to_top(h: HWND) -> i32 {
    block_activation(&BRING_WINDOW_TO_TOP, h, "BringWindowToTop")
}

extern "system" fn hk_switch_to_this_window(h: HWND, alt_tab: i32) {
    let real = move || unsafe { orig::<SwitchFn>(&SWITCH_TO_THIS_WINDOW)(h, alt_tab) };
    guard(real, move || {
        if state::agent_mode_active() {
            blocked("SwitchToThisWindow");
            return;
        }
        real()
    })
}

/// Activating show commands become their no-activate twins in agent mode:
/// SW_SHOWNORMAL/SW_RESTORE/SW_SHOWDEFAULT -> SW_SHOWNOACTIVATE, SW_SHOW -> SW_SHOWNA.
extern "system" fn hk_show_window(h: HWND, cmd: i32) -> i32 {
    let real = move |c: i32| unsafe { orig::<ShowFn>(&SHOW_WINDOW)(h, c) };
    guard(move || real(cmd), move || {
        if !state::agent_mode_active() {
            return real(cmd);
        }
        let c = match cmd {
            1 | 9 | 10 => 4,
            5 => 8,
            other => other,
        };
        if c != cmd {
            blocked("ShowWindow activation");
        }
        real(c)
    })
}

extern "system" fn hk_set_window_pos(h: HWND, after: HWND, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32 {
    const SWP_NOACTIVATE: u32 = 0x0010;
    let real = move |f: u32| unsafe { orig::<PosFn>(&SET_WINDOW_POS)(h, after, x, y, cx, cy, f) };
    guard(move || real(flags), move || {
        if state::agent_mode_active() && flags & SWP_NOACTIVATE == 0 {
            return real(flags | SWP_NOACTIVATE);
        }
        real(flags)
    })
}

/// The real foreground window, bypassing our hook.
pub fn real_foreground() -> usize {
    unsafe {
        if GET_FOREGROUND_WINDOW.load(Ordering::Acquire) != 0 {
            orig::<HwndFn>(&GET_FOREGROUND_WINDOW)() as usize
        } else {
            GetForegroundWindow() as usize
        }
    }
}

fn window_pid(hwnd: usize) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd as HWND, &mut pid) };
    pid
}

/// `focus_to`: if this process owns the real foreground window, hand the foreground to `target`
/// (a window of another process) with the original SetForegroundWindow — our hook would block
/// it in agent mode. Never activates a window of this process. Returns whether it was handed.
/// Logs handles and pids only, never window titles.
pub fn give_foreground_to(target: usize) -> bool {
    let me = std::process::id();
    let fg = real_foreground();
    if fg == 0 || window_pid(fg) != me {
        log::info!("focus_to {target:#x}: foreground {fg:#x} is not ours, nothing to give");
        return false;
    }
    if !is_window(target) {
        log::info!("focus_to {target:#x}: no such window");
        return false;
    }
    if window_pid(target) == me {
        log::info!("focus_to {target:#x}: refusing, it is our own window");
        return false;
    }
    let ok = unsafe {
        if SET_FOREGROUND_WINDOW.load(Ordering::Acquire) != 0 {
            orig::<HwndBoolFn>(&SET_FOREGROUND_WINDOW)(target as HWND)
        } else {
            SetForegroundWindow(target as HWND)
        }
    } != 0;
    log::info!("focus_to {target:#x}: foreground {fg:#x} handed over: {ok}");
    ok
}

extern "system" fn hk_get_foreground_window() -> HWND {
    guard(
        || real_foreground() as HWND,
        || {
            let h = state::bot_hwnd();
            if h != 0 { h as HWND } else { real_foreground() as HWND }
        },
    )
}

/// GetActiveWindow / GetFocus: in bot mode, NULL (= "we are not active") becomes the game window.
fn faked_focus(slot: &AtomicUsize) -> HWND {
    let real = unsafe { orig::<HwndFn>(slot)() };
    let h = state::bot_hwnd();
    if h != 0 && real.is_null() { h as HWND } else { real }
}

extern "system" fn hk_get_active_window() -> HWND {
    guard(
        || unsafe { orig::<HwndFn>(&GET_ACTIVE_WINDOW)() },
        || faked_focus(&GET_ACTIVE_WINDOW),
    )
}

extern "system" fn hk_get_focus() -> HWND {
    guard(|| unsafe { orig::<HwndFn>(&GET_FOCUS)() }, || faked_focus(&GET_FOCUS))
}

// --- window discovery --------------------------------------------------------------------------

struct FindCtx {
    pid: u32,
    best: usize,
    area: i64,
}

unsafe extern "system" fn enum_cb(hwnd: HWND, lp: isize) -> i32 {
    guard(
        || 1,
        || unsafe {
            let ctx = &mut *(lp as *mut FindCtx);
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid != ctx.pid || IsWindowVisible(hwnd) == 0 {
                return 1;
            }
            let area = window_area(hwnd as usize);
            if area > ctx.area {
                ctx.area = area;
                ctx.best = hwnd as usize;
            }
            1
        },
    )
}

/// Largest visible top-level window of this process: (hwnd, area), hwnd 0 if none.
pub fn find_game_window() -> (usize, i64) {
    let mut ctx = FindCtx { pid: std::process::id(), best: 0, area: 0 };
    unsafe { EnumWindows(Some(enum_cb), &mut ctx as *mut FindCtx as isize) };
    (ctx.best, ctx.area)
}

/// Outer window area, 0 if unknown.
pub fn window_area(hwnd: usize) -> i64 {
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    if unsafe { GetWindowRect(hwnd as HWND, &mut rc) } == 0 {
        return 0;
    }
    (rc.right - rc.left) as i64 * (rc.bottom - rc.top) as i64
}

pub fn is_window(hwnd: usize) -> bool {
    hwnd != 0 && unsafe { IsWindow(hwnd as HWND) } != 0
}

// --- subclassing -------------------------------------------------------------------------------

const GWLP_WNDPROC: i32 = -4;

const WM_ACTIVATE: u32 = 0x0006;
const WM_KILLFOCUS: u32 = 0x0008;
const WM_ACTIVATEAPP: u32 = 0x001C;
const WM_NCACTIVATE: u32 = 0x0086;
const WM_KEYFIRST: u32 = 0x0100;
const WM_KEYLAST: u32 = 0x0109;
const WM_MOUSEFIRST: u32 = 0x0200;
const WM_MOUSELAST: u32 = 0x020E;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_MBUTTONDOWN: u32 = 0x0207;
const WM_XBUTTONDOWN: u32 = 0x020B;
const WA_INACTIVE: usize = 0;
const WA_ACTIVE: usize = 1;

/// Window proc we replaced (whatever was current at subclass time, possibly a wrapper).
static PREV_PROC: AtomicIsize = AtomicIsize::new(0);
/// Window we subclassed.
static SUBCLASSED: AtomicUsize = AtomicUsize::new(0);
static UNICODE: AtomicBool = AtomicBool::new(true);
/// When false our proc is a pure pass-through (after detach, if we could not unhook).
static FILTER: AtomicBool = AtomicBool::new(false);

#[cfg(target_pointer_width = "64")]
unsafe fn get_wndproc(h: HWND, unicode: bool) -> isize {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrA, GetWindowLongPtrW};
    unsafe {
        if unicode {
            GetWindowLongPtrW(h, GWLP_WNDPROC)
        } else {
            GetWindowLongPtrA(h, GWLP_WNDPROC)
        }
    }
}

#[cfg(target_pointer_width = "64")]
unsafe fn set_wndproc(h: HWND, unicode: bool, p: isize) -> isize {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowLongPtrA, SetWindowLongPtrW};
    unsafe {
        if unicode {
            SetWindowLongPtrW(h, GWLP_WNDPROC, p)
        } else {
            SetWindowLongPtrA(h, GWLP_WNDPROC, p)
        }
    }
}

#[cfg(target_pointer_width = "32")]
unsafe fn get_wndproc(h: HWND, unicode: bool) -> isize {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowLongA, GetWindowLongW};
    unsafe {
        (if unicode { GetWindowLongW(h, GWLP_WNDPROC) } else { GetWindowLongA(h, GWLP_WNDPROC) })
            as isize
    }
}

#[cfg(target_pointer_width = "32")]
unsafe fn set_wndproc(h: HWND, unicode: bool, p: isize) -> isize {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SetWindowLongA, SetWindowLongW};
    unsafe {
        (if unicode {
            SetWindowLongW(h, GWLP_WNDPROC, p as i32)
        } else {
            SetWindowLongA(h, GWLP_WNDPROC, p as i32)
        }) as isize
    }
}

fn our_proc() -> isize {
    winseat_wndproc as *const () as usize as isize
}

/// Subclasses `hwnd` (chaining to whatever proc is current). Returns false on failure.
pub fn subclass(hwnd: usize) -> bool {
    let h = hwnd as HWND;
    if SUBCLASSED.load(Ordering::Acquire) == hwnd {
        // Our proc is still somewhere in the chain (possibly below someone else's):
        // never insert it twice, just turn filtering back on.
        FILTER.store(true, Ordering::Release);
        log::info!("window {hwnd:#x}: already subclassed, filter on");
        return true;
    }
    let other = SUBCLASSED.load(Ordering::Acquire);
    if other != 0 && is_window(other) {
        // One PREV_PROC only: chaining two live windows would cross their procs.
        log::error!("window {hwnd:#x}: still subclassing {other:#x}, refusing");
        return false;
    }
    unsafe {
        let unicode = IsWindowUnicode(h) != 0;
        let cur = get_wndproc(h, unicode);
        if cur == 0 {
            log::error!("window {hwnd:#x}: cannot read window proc");
            return false;
        }
        UNICODE.store(unicode, Ordering::Release);
        PREV_PROC.store(cur, Ordering::Release);
        SUBCLASSED.store(hwnd, Ordering::Release);
        FILTER.store(true, Ordering::Release);
        let old = set_wndproc(h, unicode, our_proc());
        if old == 0 {
            log::error!("window {hwnd:#x}: SetWindowLongPtr failed");
            FILTER.store(false, Ordering::Release);
            SUBCLASSED.store(0, Ordering::Release);
            return false;
        }
        if old != cur {
            PREV_PROC.store(old, Ordering::Release);
        }
        log::info!(
            "window {hwnd:#x}: subclassed ({}), previous proc {old:#x}",
            if unicode { "unicode" } else { "ansi" }
        );
        true
    }
}

/// Undoes `subclass`. If someone subclassed after us, our proc stays in the chain as a pure
/// pass-through. Returns true if the original proc was restored.
pub fn unsubclass() -> bool {
    FILTER.store(false, Ordering::Release);
    let hwnd = SUBCLASSED.load(Ordering::Acquire);
    if !is_window(hwnd) {
        SUBCLASSED.store(0, Ordering::Release);
        return true;
    }
    let h = hwnd as HWND;
    let unicode = UNICODE.load(Ordering::Acquire);
    unsafe {
        if get_wndproc(h, unicode) == our_proc() {
            set_wndproc(h, unicode, PREV_PROC.load(Ordering::Acquire));
            SUBCLASSED.store(0, Ordering::Release);
            log::info!("window {hwnd:#x}: window proc restored");
            true
        } else {
            log::warn!("window {hwnd:#x}: proc was re-subclassed by someone else; staying as pass-through");
            false
        }
    }
}

/// Re-activates filtering after `detach` (re-subclasses if we were removed).
pub fn resubclass() -> bool {
    let hwnd = state::hwnd();
    if hwnd == 0 {
        return false;
    }
    subclass(hwnd)
}

pub fn subclassed_window() -> usize {
    SUBCLASSED.load(Ordering::Acquire)
}

unsafe fn call_prev(h: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    let prev = PREV_PROC.load(Ordering::Acquire);
    let unicode = UNICODE.load(Ordering::Acquire);
    unsafe {
        if prev == 0 {
            return if unicode { DefWindowProcW(h, msg, wp, lp) } else { DefWindowProcA(h, msg, wp, lp) };
        }
        let f: WNDPROC = std::mem::transmute::<isize, WNDPROC>(prev);
        if unicode {
            CallWindowProcW(f, h, msg, wp, lp)
        } else {
            CallWindowProcA(f, h, msg, wp, lp)
        }
    }
}

/// Auto mode: give the game back to the bot if the owner left it.
fn auto_back_to_bot_if_left(hwnd: usize, deactivating: bool) {
    let s = state::lock();
    let owned_by_human = s.mode == Mode::Auto && s.auto_human;
    drop(s);
    if owned_by_human && (deactivating || real_foreground() != hwnd) {
        state::update(|s| s.auto_human = false);
    }
}

fn is_button_down(msg: u32) -> bool {
    matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN)
}

unsafe extern "system" fn winseat_wndproc(h: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    guard(
        || unsafe { call_prev(h, msg, wp, lp) },
        || unsafe {
            if !FILTER.load(Ordering::Acquire) {
                return call_prev(h, msg, wp, lp);
            }
            let hwnd = h as usize;
            let mut wp = wp;
            match msg {
                WM_ACTIVATEAPP => {
                    if wp == 0 {
                        auto_back_to_bot_if_left(hwnd, true);
                        if state::bot_active() {
                            wp = 1;
                        }
                    }
                }
                WM_ACTIVATE => {
                    if wp & 0xFFFF == WA_INACTIVE {
                        auto_back_to_bot_if_left(hwnd, false);
                        if state::bot_active() {
                            wp = (wp & !0xFFFF) | WA_ACTIVE;
                        }
                    }
                }
                WM_NCACTIVATE => {
                    if wp == 0 {
                        auto_back_to_bot_if_left(hwnd, false);
                        if state::bot_active() {
                            wp = 1;
                        }
                    }
                }
                WM_KILLFOCUS => {
                    auto_back_to_bot_if_left(hwnd, false);
                    if state::bot_active() {
                        return 0;
                    }
                }
                m if (WM_KEYFIRST..=WM_KEYLAST).contains(&m)
                    || (WM_MOUSEFIRST..=WM_MOUSELAST).contains(&m) =>
                {
                    let ours = state::lock().take_pending(msg, wp, lp);
                    if !ours {
                        if is_button_down(msg) {
                            let auto_bot = {
                                let s = state::lock();
                                s.mode == Mode::Auto && !s.auto_human && s.is_bot()
                            };
                            if auto_bot && real_foreground() == hwnd {
                                log::info!("auto: owner clicked into the game window");
                                state::update(|s| s.auto_human = true);
                            }
                        }
                        if state::bot_active() {
                            return 0;
                        }
                    }
                }
                _ => {}
            }
            call_prev(h, msg, wp, lp)
        },
    )
}
