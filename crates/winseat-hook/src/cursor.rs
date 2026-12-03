//! user32 cursor hooks: GetCursorPos, SetCursorPos, ClipCursor, GetCursorInfo,
//! GetPhysicalCursorPos. In bot mode the game sees ClientToScreen(virtual position) and never
//! moves or clips the real cursor.

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{HMODULE, HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows_sys::Win32::UI::WindowsAndMessaging::{ClipCursor, GetClientRect, GetCursorPos};

use crate::hooks::{self, guard, orig};
use crate::state;

static GET_CURSOR_POS: AtomicUsize = AtomicUsize::new(0);
static SET_CURSOR_POS: AtomicUsize = AtomicUsize::new(0);
static CLIP_CURSOR: AtomicUsize = AtomicUsize::new(0);
static GET_CURSOR_INFO: AtomicUsize = AtomicUsize::new(0);
static GET_PHYSICAL_CURSOR_POS: AtomicUsize = AtomicUsize::new(0);

type GetPosFn = unsafe extern "system" fn(*mut POINT) -> i32;
type SetPosFn = unsafe extern "system" fn(i32, i32) -> i32;
type ClipFn = unsafe extern "system" fn(*const RECT) -> i32;
type InfoFn = unsafe extern "system" fn(*mut CursorInfo) -> i32;

/// CURSORINFO.
#[repr(C)]
#[allow(dead_code)]
pub struct CursorInfo {
    cb_size: u32,
    flags: u32,
    h_cursor: *mut c_void,
    pt_screen_pos: POINT,
}

pub unsafe fn install(user32: HMODULE) {
    unsafe {
        hooks::install_exports(user32, &[
            ("GetCursorPos", hk_get_cursor_pos as *const (), &GET_CURSOR_POS),
            ("SetCursorPos", hk_set_cursor_pos as *const (), &SET_CURSOR_POS),
            ("ClipCursor", hk_clip_cursor as *const (), &CLIP_CURSOR),
            ("GetCursorInfo", hk_get_cursor_info as *const (), &GET_CURSOR_INFO),
            ("GetPhysicalCursorPos", hk_get_physical_cursor_pos as *const (), &GET_PHYSICAL_CURSOR_POS),
        ]);
    }
}

// --- originals ---------------------------------------------------------------------------------

unsafe fn real_get_cursor_pos(p: *mut POINT) -> i32 {
    unsafe {
        if GET_CURSOR_POS.load(Ordering::Acquire) != 0 {
            orig::<GetPosFn>(&GET_CURSOR_POS)(p)
        } else {
            GetCursorPos(p)
        }
    }
}

unsafe fn real_get_physical_cursor_pos(p: *mut POINT) -> i32 {
    unsafe { orig::<GetPosFn>(&GET_PHYSICAL_CURSOR_POS)(p) }
}

unsafe fn real_set_cursor_pos(x: i32, y: i32) -> i32 {
    unsafe { orig::<SetPosFn>(&SET_CURSOR_POS)(x, y) }
}

unsafe fn real_clip_cursor(r: *const RECT) -> i32 {
    unsafe {
        if CLIP_CURSOR.load(Ordering::Acquire) != 0 {
            orig::<ClipFn>(&CLIP_CURSOR)(r)
        } else {
            ClipCursor(r)
        }
    }
}

unsafe fn real_get_cursor_info(p: *mut CursorInfo) -> i32 {
    unsafe { orig::<InfoFn>(&GET_CURSOR_INFO)(p) }
}

// --- helpers -----------------------------------------------------------------------------------

/// Virtual cursor in screen coordinates, if the game is in effective bot mode.
fn virtual_screen_pos() -> Option<POINT> {
    let hwnd = state::bot_hwnd();
    if hwnd == 0 {
        return None;
    }
    let (x, y) = {
        let s = state::lock();
        (s.x, s.y)
    };
    let mut pt = POINT { x, y };
    unsafe { ClientToScreen(hwnd as HWND, &mut pt) };
    Some(pt)
}

/// Real cursor position (screen), bypassing our hook.
pub fn real_cursor_pos() -> Option<POINT> {
    let mut pt = POINT { x: 0, y: 0 };
    (unsafe { real_get_cursor_pos(&mut pt) } != 0).then_some(pt)
}

/// The real cursor in client coordinates of the game window, with the client size:
/// (x, y, client_w, client_h).
pub fn real_cursor_in_client() -> Option<(i32, i32, i32, i32)> {
    let hwnd = state::hwnd();
    if hwnd == 0 {
        return None;
    }
    let mut pt = real_cursor_pos()?;
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    unsafe {
        ScreenToClient(hwnd as HWND, &mut pt);
        GetClientRect(hwnd as HWND, &mut rc);
    }
    Some((pt.x, pt.y, rc.right - rc.left, rc.bottom - rc.top))
}

/// Called after switching from human to bot: free the real cursor, resync the virtual cursor
/// with the real one when it is inside the client area (else the client centre), drop stale
/// DirectInput events.
pub fn on_enter_bot() {
    unsafe { real_clip_cursor(std::ptr::null()) };
    let hwnd = state::hwnd();
    if hwnd == 0 {
        return;
    }
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    unsafe { GetClientRect(hwnd as HWND, &mut rc) };
    let mut pos = POINT { x: rc.right / 2, y: rc.bottom / 2 };
    if let Some(mut pt) = real_cursor_pos() {
        unsafe { ScreenToClient(hwnd as HWND, &mut pt) };
        if pt.x >= 0 && pt.y >= 0 && pt.x < rc.right && pt.y < rc.bottom {
            pos = pt;
        }
    }
    let mut s = state::lock();
    s.x = pos.x;
    s.y = pos.y;
    s.clear_di_queues();
}

// --- hooks -------------------------------------------------------------------------------------

/// GetCursorPos / GetPhysicalCursorPos body: the virtual position in bot mode, else `real`.
fn get_pos(p: *mut POINT, real: unsafe fn(*mut POINT) -> i32) -> i32 {
    guard(
        move || unsafe { real(p) },
        move || {
            if !p.is_null() {
                if let Some(pt) = virtual_screen_pos() {
                    unsafe { *p = pt };
                    return 1;
                }
            }
            unsafe { real(p) }
        },
    )
}

extern "system" fn hk_get_cursor_pos(p: *mut POINT) -> i32 {
    get_pos(p, real_get_cursor_pos)
}

extern "system" fn hk_get_physical_cursor_pos(p: *mut POINT) -> i32 {
    get_pos(p, real_get_physical_cursor_pos)
}

extern "system" fn hk_set_cursor_pos(x: i32, y: i32) -> i32 {
    guard(
        move || unsafe { real_set_cursor_pos(x, y) },
        move || {
            if !state::agent_mode_active() {
                return unsafe { real_set_cursor_pos(x, y) };
            }
            let hwnd = state::hwnd();
            if hwnd == 0 {
                // Bot mode while the game window is re-created: swallow, never move the real
                // cursor.
                return 1;
            }
            let mut pt = POINT { x, y };
            unsafe { ScreenToClient(hwnd as HWND, &mut pt) };
            state::lock().warp(pt.x, pt.y);
            1
        },
    )
}

extern "system" fn hk_clip_cursor(r: *const RECT) -> i32 {
    guard(
        move || unsafe { real_clip_cursor(r) },
        move || {
            if state::agent_mode_active() {
                return 1;
            }
            unsafe { real_clip_cursor(r) }
        },
    )
}

extern "system" fn hk_get_cursor_info(p: *mut CursorInfo) -> i32 {
    guard(
        move || unsafe { real_get_cursor_info(p) },
        move || {
            let r = unsafe { real_get_cursor_info(p) };
            if r != 0 && !p.is_null() {
                if let Some(pt) = virtual_screen_pos() {
                    unsafe { (*p).pt_screen_pos = pt };
                }
            }
            r
        },
    )
}
