//! Raw Input: GetRawInputData / GetRawInputBuffer hooks.
//!
//! Virtual input is delivered as posted WM_INPUT messages carrying fake HRAWINPUT handles
//! (state::RAW_TAG | n); the GetRawInputData hook serves those from the state. Real device data
//! is neutralised in bot mode (mouse motion/buttons zeroed, keys turned into a no-op key-up).
//! Limitation: virtual events are not injected into GetRawInputBuffer results, which only
//! drains (and in bot mode hides) real input.

// FFI layouts below are written whole, so some fields are never read.
#![allow(dead_code)]

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;
use std::sync::atomic::AtomicUsize;

use windows_sys::Win32::Foundation::{HMODULE, HWND};
use windows_sys::Win32::UI::Input::{GetRegisteredRawInputDevices, RAWINPUTDEVICE};
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::hooks::{self, guard, orig};
use crate::state::{self, RawEvent};

static GET_RAW_INPUT_DATA: AtomicUsize = AtomicUsize::new(0);
static GET_RAW_INPUT_BUFFER: AtomicUsize = AtomicUsize::new(0);

type GetRawInputDataFn = unsafe extern "system" fn(*mut c_void, u32, *mut c_void, *mut u32, u32) -> u32;
type GetRawInputBufferFn = unsafe extern "system" fn(*mut c_void, *mut u32, u32) -> u32;

const RID_INPUT: u32 = 0x1000_0003;
const RID_HEADER: u32 = 0x1000_0005;
const RIM_TYPEMOUSE: u32 = 0;
const RIM_TYPEKEYBOARD: u32 = 1;
const RI_KEY_BREAK: u16 = 1;
const RI_KEY_E0: u16 = 2;
const RI_MOUSE_WHEEL: u16 = 0x0400;
const RI_MOUSE_HWHEEL: u16 = 0x0800;
const WM_INPUT: u32 = 0x00FF;
const WM_KEYUP: u32 = 0x0101;
const FAIL: u32 = u32::MAX;

/// RAWINPUTHEADER.
#[repr(C)]
#[derive(Clone, Copy)]
struct RawHeader {
    dw_type: u32,
    dw_size: u32,
    h_device: *mut c_void,
    w_param: usize,
}

/// RAWMOUSE (24 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
struct RawMouse {
    us_flags: u16,
    _pad: u16,
    us_button_flags: u16,
    us_button_data: u16,
    ul_raw_buttons: u32,
    l_last_x: i32,
    l_last_y: i32,
    ul_extra_information: u32,
}

/// RAWKEYBOARD (16 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
struct RawKeyboard {
    make_code: u16,
    flags: u16,
    reserved: u16,
    vkey: u16,
    message: u32,
    extra_information: u32,
}

pub unsafe fn install(user32: HMODULE) {
    unsafe {
        hooks::install_exports(user32, &[
            ("GetRawInputData", hk_get_raw_input_data as *const (), &GET_RAW_INPUT_DATA),
            ("GetRawInputBuffer", hk_get_raw_input_buffer as *const (), &GET_RAW_INPUT_BUFFER),
        ]);
    }
}

// --- sending virtual raw input -----------------------------------------------------------------

/// Target windows registered for raw mouse / keyboard input (game window if hwndTarget is 0).
fn registered_targets(game: usize) -> (Option<usize>, Option<usize>) {
    let mut n: u32 = 0;
    let sz = size_of::<RAWINPUTDEVICE>() as u32;
    unsafe { GetRegisteredRawInputDevices(null_mut(), &mut n, sz) };
    if n == 0 {
        return (None, None);
    }
    let mut v: Vec<RAWINPUTDEVICE> = vec![unsafe { std::mem::zeroed() }; n as usize];
    let got = unsafe { GetRegisteredRawInputDevices(v.as_mut_ptr(), &mut n, sz) };
    if got == FAIL {
        return (None, None);
    }
    let (mut mouse, mut kbd) = (None, None);
    for d in v.iter().take(got as usize) {
        let target = if d.hwndTarget.is_null() { game } else { d.hwndTarget as usize };
        if d.usUsagePage == 1 && d.usUsage == 2 {
            mouse = Some(target);
        } else if d.usUsagePage == 1 && d.usUsage == 6 {
            kbd = Some(target);
        }
    }
    (mouse, kbd)
}

fn post(ev: RawEvent) {
    let (game, enabled) = {
        let s = state::lock();
        (s.hwnd, s.is_bot() && s.opts.raw_input)
    };
    if !enabled {
        return;
    }
    let (mouse, kbd) = registered_targets(game);
    let target = match ev {
        RawEvent::Mouse { .. } => mouse,
        RawEvent::Keyboard { .. } => kbd,
    };
    if let Some(t) = target {
        let h = state::lock().add_raw(ev);
        unsafe { PostMessageW(t as HWND, WM_INPUT, 0, h as isize) };
    }
}

/// Virtual mouse motion / button change (RI_MOUSE_* button flags).
pub fn send_mouse(dx: i32, dy: i32, button_flags: u16) {
    if dx != 0 || dy != 0 || button_flags != 0 {
        post(RawEvent::Mouse { dx, dy, button_flags, button_data: 0 });
    }
}

/// Virtual wheel: RI_MOUSE_WHEEL / RI_MOUSE_HWHEEL with usButtonData = delta (signed 16-bit).
pub fn send_wheel(delta: i16, horizontal: bool) {
    if delta != 0 {
        let button_flags = if horizontal { RI_MOUSE_HWHEEL } else { RI_MOUSE_WHEEL };
        post(RawEvent::Mouse { dx: 0, dy: 0, button_flags, button_data: delta as u16 });
    }
}

/// Virtual key change.
pub fn send_key(scan: u8, extended: bool, vk: u8, down: bool, message: u32) {
    let mut flags = if down { 0 } else { RI_KEY_BREAK };
    if extended {
        flags |= RI_KEY_E0;
    }
    post(RawEvent::Keyboard { make: scan as u16, flags, vk: vk as u16, message });
}

// --- serving ------------------------------------------------------------------------------------

fn build(ev: RawEvent) -> (RawHeader, [u8; 24], usize) {
    let mut body = [0u8; 24];
    let (ty, len) = match ev {
        RawEvent::Mouse { dx, dy, button_flags, button_data } => {
            let m = RawMouse {
                us_flags: 0, // MOUSE_MOVE_RELATIVE
                _pad: 0,
                us_button_flags: button_flags,
                us_button_data: button_data,
                ul_raw_buttons: 0,
                l_last_x: dx,
                l_last_y: dy,
                ul_extra_information: 0,
            };
            unsafe { (body.as_mut_ptr() as *mut RawMouse).write_unaligned(m) };
            (RIM_TYPEMOUSE, size_of::<RawMouse>())
        }
        RawEvent::Keyboard { make, flags, vk, message } => {
            let k = RawKeyboard {
                make_code: make,
                flags,
                reserved: 0,
                vkey: vk,
                message,
                extra_information: 0,
            };
            unsafe { (body.as_mut_ptr() as *mut RawKeyboard).write_unaligned(k) };
            (RIM_TYPEKEYBOARD, size_of::<RawKeyboard>())
        }
    };
    let header = RawHeader {
        dw_type: ty,
        dw_size: (size_of::<RawHeader>() + len) as u32,
        h_device: null_mut(),
        w_param: 0, // RIM_INPUT
    };
    (header, body, len)
}

unsafe fn serve_fake(ev: RawEvent, cmd: u32, data: *mut c_void, size: *mut u32, header_size: u32) -> u32 {
    if size.is_null() || header_size as usize != size_of::<RawHeader>() {
        return FAIL;
    }
    let (header, body, len) = build(ev);
    let need = match cmd {
        RID_HEADER => size_of::<RawHeader>(),
        RID_INPUT => size_of::<RawHeader>() + len,
        _ => return FAIL,
    };
    unsafe {
        if data.is_null() {
            *size = need as u32;
            return 0;
        }
        if (*size as usize) < need {
            *size = need as u32;
            return FAIL;
        }
        let out = data as *mut u8;
        (out as *mut RawHeader).write_unaligned(header);
        if cmd == RID_INPUT {
            std::ptr::copy_nonoverlapping(body.as_ptr(), out.add(size_of::<RawHeader>()), len);
        }
    }
    need as u32
}

/// Hides real device data in a RAWINPUT returned by the original (bot mode).
unsafe fn neutralize(data: *mut c_void, len: usize) {
    let hs = size_of::<RawHeader>();
    unsafe {
        let header = (data as *const RawHeader).read_unaligned();
        let body = (data as *mut u8).add(hs);
        match header.dw_type {
            RIM_TYPEMOUSE if len >= hs + size_of::<RawMouse>() => {
                std::ptr::write_bytes(body, 0, size_of::<RawMouse>());
            }
            RIM_TYPEKEYBOARD if len >= hs + size_of::<RawKeyboard>() => {
                let k = RawKeyboard {
                    make_code: 0,
                    flags: RI_KEY_BREAK,
                    reserved: 0,
                    vkey: 0xFF,
                    message: WM_KEYUP,
                    extra_information: 0,
                };
                (body as *mut RawKeyboard).write_unaligned(k);
            }
            _ => {}
        }
    }
}

extern "system" fn hk_get_raw_input_data(
    h: *mut c_void,
    cmd: u32,
    data: *mut c_void,
    size: *mut u32,
    header_size: u32,
) -> u32 {
    let real = move || unsafe {
        orig::<GetRawInputDataFn>(&GET_RAW_INPUT_DATA)(h, cmd, data, size, header_size)
    };
    guard(real, move || {
        let fake = state::lock().find_raw(h as usize);
        if let Some(ev) = fake {
            return unsafe { serve_fake(ev, cmd, data, size, header_size) };
        }
        let r = real();
        if state::bot_active()
            && cmd == RID_INPUT
            && !data.is_null()
            && r != FAIL
            && r as usize >= size_of::<RawHeader>()
        {
            unsafe { neutralize(data, r as usize) };
        }
        r
    })
}

extern "system" fn hk_get_raw_input_buffer(data: *mut c_void, size: *mut u32, header_size: u32) -> u32 {
    let real = move || unsafe { orig::<GetRawInputBufferFn>(&GET_RAW_INPUT_BUFFER)(data, size, header_size) };
    guard(real, move || {
        let r = real();
        if state::bot_active() && !data.is_null() && r != FAIL && r > 0 {
            // The real records were consumed; report none.
            return 0;
        }
        r
    })
}
