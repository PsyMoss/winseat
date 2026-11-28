//! user32 keyboard-state hooks: GetAsyncKeyState, GetKeyState, GetKeyboardState (answered from
//! the virtual key table in bot mode, mouse buttons as VK 1/2/4), plus TranslateMessage.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::UI::WindowsAndMessaging::MSG;

use crate::hooks::{self, guard, orig};
use crate::state;

static GET_ASYNC_KEY_STATE: AtomicUsize = AtomicUsize::new(0);
static GET_KEY_STATE: AtomicUsize = AtomicUsize::new(0);
static GET_KEYBOARD_STATE: AtomicUsize = AtomicUsize::new(0);
static TRANSLATE_MESSAGE: AtomicUsize = AtomicUsize::new(0);

/// WM_KEYDOWNs (hwnd, vk, lParam) we posted with our own WM_CHAR: TranslateMessage would make a
/// second WM_CHAR from them (doubled letters in Chromium), so their translation is swallowed.
static OWN_KEYDOWNS: Mutex<VecDeque<(usize, usize, isize)>> = Mutex::new(VecDeque::new());
const OWN_KEYDOWNS_MAX: usize = 64;

pub fn note_own_keydown(hwnd: usize, vk: usize, lparam: isize) {
    let mut q = OWN_KEYDOWNS.lock().unwrap_or_else(|e| e.into_inner());
    if q.len() >= OWN_KEYDOWNS_MAX {
        q.pop_front(); // the app does not translate: forget the oldest
    }
    q.push_back((hwnd, vk, lparam));
}

fn take_own_keydown(hwnd: usize, vk: usize, lparam: isize) -> bool {
    let mut q = OWN_KEYDOWNS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = q.iter().position(|e| *e == (hwnd, vk, lparam)) {
        q.remove(i);
        true
    } else {
        false
    }
}

type TranslateFn = unsafe extern "system" fn(*const MSG) -> i32;

extern "system" fn hk_translate_message(msg: *const MSG) -> i32 {
    let real = move || unsafe { orig::<TranslateFn>(&TRANSLATE_MESSAGE)(msg) };
    guard(real, move || {
        if !msg.is_null() {
            let m = unsafe { &*msg };
            if m.message == 0x0100 && take_own_keydown(m.hwnd as usize, m.wParam, m.lParam) {
                return 1; // our WM_CHAR is already queued
            }
        }
        real()
    })
}

type KeyFn = unsafe extern "system" fn(i32) -> i16;
type KeyboardFn = unsafe extern "system" fn(*mut u8) -> i32;

pub unsafe fn install(user32: HMODULE) {
    unsafe {
        hooks::install_exports(user32, &[
            ("GetAsyncKeyState", hk_get_async_key_state as *const (), &GET_ASYNC_KEY_STATE),
            ("GetKeyState", hk_get_key_state as *const (), &GET_KEY_STATE),
            ("GetKeyboardState", hk_get_keyboard_state as *const (), &GET_KEYBOARD_STATE),
            ("TranslateMessage", hk_translate_message as *const (), &TRANSLATE_MESSAGE),
        ]);
    }
}

extern "system" fn hk_get_async_key_state(vk: i32) -> i16 {
    let real = move || unsafe { orig::<KeyFn>(&GET_ASYNC_KEY_STATE)(vk) };
    guard(real, move || {
        if state::bot_active() {
            return state::lock().async_key_state(vk);
        }
        real()
    })
}

extern "system" fn hk_get_key_state(vk: i32) -> i16 {
    let real = move || unsafe { orig::<KeyFn>(&GET_KEY_STATE)(vk) };
    guard(real, move || {
        if state::bot_active() {
            return state::lock().key_state(vk);
        }
        real()
    })
}

extern "system" fn hk_get_keyboard_state(buf: *mut u8) -> i32 {
    let real = move || unsafe { orig::<KeyboardFn>(&GET_KEYBOARD_STATE)(buf) };
    guard(real, move || {
        if state::bot_active() && !buf.is_null() {
            let table = state::lock().vk;
            unsafe { std::ptr::copy_nonoverlapping(table.as_ptr(), buf, 256) };
            return 1;
        }
        real()
    })
}
