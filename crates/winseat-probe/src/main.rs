//! winseat-probe.exe — the test app of the Winseat end-to-end test (tests/e2e/run_e2e.py).
//!
//! ```text
//! winseat-probe --out <path>
//! ```
//!
//! Opens one normal top-level window "Winseat Probe" (800x600 client area, shown without
//! activating it) and appends one JSON object per line to `<path>` for everything it sees:
//!
//! * `src:"msg"`  — window messages: keys, chars, mouse, wheel, activation, focus.
//! * `src:"raw"`  — WM_INPUT (Raw Input, mouse + keyboard, RIDEV_INPUTSINK).
//! * `src:"poll"` — a 60 Hz timer logging changes of GetCursorPos (client coordinates),
//!   GetAsyncKeyState / GetKeyState / GetKeyboardState for VK 1..254, and whether
//!   GetForegroundWindow / GetFocus / GetActiveWindow return this window.
//! * `src:"di"`   — DirectInput 8 keyboard + mouse (buffered data and device state).
//! * `src:"init"` — start-up facts (pid, hwnd, bitness, client size, registrations).
//!
//! Every record has `t_ms` (milliseconds since start). Lines are flushed one by one.
//! The window works the same when it is not the foreground window; it never moves the cursor
//! or takes focus itself.
//!
//! TODO: XInput (XInputGetState for pads 0..3) once the hook fakes XInput.
//!
//! GUI subsystem: no console window of its own (errors still reach a redirected stderr).

#![windows_subsystem = "windows"]

mod di;
mod out;

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{GetStockObject, ScreenToClient, WHITE_BRUSH};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetActiveWindow, GetAsyncKeyState, GetFocus, GetKeyState, GetKeyboardState,
};
use windows_sys::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUTDEVICE, RID_INPUT, RIDEV_INPUTSINK, RegisterRawInputDevices,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRect, CS_DBLCLKS, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW,
    GetClientRect, GetCursorPos, GetForegroundWindow, GetMessageW, IDC_ARROW, LoadCursorW, MSG,
    PostQuitMessage, RegisterClassExW, SW_SHOWNOACTIVATE, SetTimer, ShowWindow, TranslateMessage,
    WNDCLASSEXW, WS_OVERLAPPEDWINDOW,
};

use out::Rec;

const CLIENT_W: i32 = 800;
const CLIENT_H: i32 = 600;
const TIMER_ID: usize = 1;
/// ~60 Hz (the timer resolution is ~15.6 ms anyway).
const TIMER_MS: u32 = 16;

const WM_DESTROY: u32 = 0x0002;
const WM_ACTIVATE: u32 = 0x0006;
const WM_SETFOCUS: u32 = 0x0007;
const WM_KILLFOCUS: u32 = 0x0008;
const WM_ACTIVATEAPP: u32 = 0x001C;
const WM_NCACTIVATE: u32 = 0x0086;
const WM_INPUT: u32 = 0x00FF;
const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_CHAR: u32 = 0x0102;
const WM_DEADCHAR: u32 = 0x0103;
const WM_SYSKEYDOWN: u32 = 0x0104;
const WM_SYSKEYUP: u32 = 0x0105;
const WM_SYSCHAR: u32 = 0x0106;
const WM_SYSDEADCHAR: u32 = 0x0107;
const WM_UNICHAR: u32 = 0x0109;
const WM_TIMER: u32 = 0x0113;
const WM_SYSCOMMAND: u32 = 0x0112;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_XBUTTONDBLCLK: u32 = 0x020D;
const WM_MOUSEHWHEEL: u32 = 0x020E;
const SC_KEYMENU: usize = 0xF100;
const UNICODE_NOCHAR: usize = 0xFFFF;

fn msg_name(msg: u32) -> Option<&'static str> {
    Some(match msg {
        WM_ACTIVATE => "WM_ACTIVATE",
        WM_SETFOCUS => "WM_SETFOCUS",
        WM_KILLFOCUS => "WM_KILLFOCUS",
        WM_ACTIVATEAPP => "WM_ACTIVATEAPP",
        WM_NCACTIVATE => "WM_NCACTIVATE",
        WM_KEYDOWN => "WM_KEYDOWN",
        WM_KEYUP => "WM_KEYUP",
        WM_CHAR => "WM_CHAR",
        WM_DEADCHAR => "WM_DEADCHAR",
        WM_SYSKEYDOWN => "WM_SYSKEYDOWN",
        WM_SYSKEYUP => "WM_SYSKEYUP",
        WM_SYSCHAR => "WM_SYSCHAR",
        WM_SYSDEADCHAR => "WM_SYSDEADCHAR",
        WM_UNICHAR => "WM_UNICHAR",
        WM_MOUSEMOVE => "WM_MOUSEMOVE",
        0x0201 => "WM_LBUTTONDOWN",
        0x0202 => "WM_LBUTTONUP",
        0x0203 => "WM_LBUTTONDBLCLK",
        0x0204 => "WM_RBUTTONDOWN",
        0x0205 => "WM_RBUTTONUP",
        0x0206 => "WM_RBUTTONDBLCLK",
        0x0207 => "WM_MBUTTONDOWN",
        0x0208 => "WM_MBUTTONUP",
        0x0209 => "WM_MBUTTONDBLCLK",
        WM_MOUSEWHEEL => "WM_MOUSEWHEEL",
        0x020B => "WM_XBUTTONDOWN",
        0x020C => "WM_XBUTTONUP",
        WM_XBUTTONDBLCLK => "WM_XBUTTONDBLCLK",
        WM_MOUSEHWHEEL => "WM_MOUSEHWHEEL",
        _ => return None,
    })
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn lo16(v: usize) -> u16 {
    (v & 0xFFFF) as u16
}

fn hi16(v: usize) -> u16 {
    ((v >> 16) & 0xFFFF) as u16
}

fn hwnd_u64(h: HWND) -> u64 {
    h as usize as u64
}

// ---------------------------------------------------------------------------------------------
// Poll state (UI thread only)

struct Probe {
    hwnd: HWND,
    async_down: [bool; 256],
    /// GetKeyState & 0x8001 (down, toggled).
    key_state: [u16; 256],
    /// GetKeyboardState & 0x81.
    kb_state: [u8; 256],
    cursor: Option<(i32, i32, bool)>,
    focus: Option<(bool, bool, bool)>,
    di: Option<di::DInput>,
}

thread_local! {
    static PROBE: RefCell<Option<Probe>> = const { RefCell::new(None) };
}

impl Probe {
    fn poll(&mut self) {
        let hwnd = self.hwnd;

        // Cursor, converted to client coordinates.
        let mut pt = POINT { x: 0, y: 0 };
        let ok = unsafe { GetCursorPos(&mut pt) } != 0;
        let (sx, sy) = (pt.x, pt.y);
        if ok {
            unsafe { ScreenToClient(hwnd, &mut pt) };
        }
        let cur = (pt.x, pt.y, ok);
        if self.cursor != Some(cur) {
            self.cursor = Some(cur);
            Rec::new("poll")
                .str("what", "cursor")
                .int("x", pt.x as i64)
                .int("y", pt.y as i64)
                .int("sx", sx as i64)
                .int("sy", sy as i64)
                .boolean("ok", ok)
                .emit();
        }

        // Keys.
        for vk in 1..=254usize {
            let a = unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000 != 0;
            if a != self.async_down[vk] {
                self.async_down[vk] = a;
                Rec::new("poll").str("what", "async").uint("vk", vk as u64).boolean("down", a).emit();
            }
            let k = unsafe { GetKeyState(vk as i32) } as u16 & 0x8001;
            if k != self.key_state[vk] {
                self.key_state[vk] = k;
                Rec::new("poll")
                    .str("what", "keystate")
                    .uint("vk", vk as u64)
                    .boolean("down", k & 0x8000 != 0)
                    .boolean("toggled", k & 1 != 0)
                    .emit();
            }
        }
        let mut kb = [0u8; 256];
        if unsafe { GetKeyboardState(kb.as_mut_ptr()) } != 0 {
            for vk in 1..=254usize {
                let v = kb[vk] & 0x81;
                if v != self.kb_state[vk] {
                    self.kb_state[vk] = v;
                    Rec::new("poll")
                        .str("what", "kbstate")
                        .uint("vk", vk as u64)
                        .boolean("down", v & 0x80 != 0)
                        .boolean("toggled", v & 1 != 0)
                        .emit();
                }
            }
        }

        // Focus as the app sees it.
        let (fg, fo, ac) = unsafe { (GetForegroundWindow(), GetFocus(), GetActiveWindow()) };
        let now = (fg == hwnd, fo == hwnd, ac == hwnd);
        if self.focus != Some(now) {
            self.focus = Some(now);
            Rec::new("poll")
                .str("what", "focus")
                .boolean("foreground", now.0)
                .boolean("focus", now.1)
                .boolean("active", now.2)
                .uint("foreground_hwnd", hwnd_u64(fg))
                .uint("focus_hwnd", hwnd_u64(fo))
                .uint("active_hwnd", hwnd_u64(ac))
                .emit();
        }

        if let Some(d) = self.di.as_mut() {
            d.poll(hwnd);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Messages

fn log_message(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) {
    let Some(name) = msg_name(msg) else {
        return;
    };
    let lpu = lp as usize;
    let r = Rec::new("msg").str("msg", name).uint("wp", wp as u64).uint("lp", lpu as u64);
    let r = match msg {
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => r
            .uint("vk", wp as u64)
            .uint("scan", ((lpu >> 16) & 0xFF) as u64)
            .boolean("ext", (lpu >> 24) & 1 != 0)
            .boolean("alt", (lpu >> 29) & 1 != 0)
            .boolean("prev", (lpu >> 30) & 1 != 0)
            .boolean("up", (lpu >> 31) & 1 != 0)
            .uint("repeat", (lpu & 0xFFFF) as u64),
        WM_CHAR | WM_DEADCHAR | WM_SYSCHAR | WM_SYSDEADCHAR => {
            let cu = lo16(wp) as u32;
            let ch = char::from_u32(cu).map(|c| c.to_string());
            r.uint("cu", cu as u64)
                .opt_str("ch", ch.as_deref())
                .uint("scan", ((lpu >> 16) & 0xFF) as u64)
                .boolean("ext", (lpu >> 24) & 1 != 0)
        }
        WM_UNICHAR => {
            let ch = char::from_u32(wp as u32).map(|c| c.to_string());
            r.uint("cp", wp as u64).opt_str("ch", ch.as_deref())
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            // Wheel messages carry screen coordinates.
            let mut pt = POINT { x: lo16(lpu) as i16 as i32, y: hi16(lpu) as i16 as i32 };
            let (sx, sy) = (pt.x, pt.y);
            unsafe { ScreenToClient(hwnd, &mut pt) };
            r.int("delta", hi16(wp) as i16 as i64)
                .uint("mk", lo16(wp) as u64)
                .int("sx", sx as i64)
                .int("sy", sy as i64)
                .int("x", pt.x as i64)
                .int("y", pt.y as i64)
        }
        WM_MOUSEMOVE..=WM_XBUTTONDBLCLK => r
            .int("x", lo16(lpu) as i16 as i64)
            .int("y", hi16(lpu) as i16 as i64)
            .uint("mk", lo16(wp) as u64)
            .uint("xbutton", hi16(wp) as u64),
        WM_ACTIVATE => r
            .uint("state", lo16(wp) as u64)
            .boolean("minimized", hi16(wp) != 0)
            .uint("other", lpu as u64),
        WM_ACTIVATEAPP => r.boolean("active", wp != 0).uint("thread", lpu as u64),
        WM_NCACTIVATE => r.boolean("active", wp != 0),
        WM_SETFOCUS | WM_KILLFOCUS => r.uint("other", wp as u64),
        _ => r,
    };
    r.emit();
}

/// RAWINPUTHEADER.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct RawHeader {
    dw_type: u32,
    dw_size: u32,
    h_device: *mut c_void,
    w_param: usize,
}

/// RAWMOUSE.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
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

/// RAWKEYBOARD.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct RawKeyboard {
    make_code: u16,
    flags: u16,
    reserved: u16,
    vkey: u16,
    message: u32,
    extra_information: u32,
}

fn on_raw_input(wp: WPARAM, lp: LPARAM) {
    // 8-byte aligned buffer, larger than any mouse/keyboard RAWINPUT.
    let mut buf = [0u64; 32];
    let mut size: u32 = size_of::<[u64; 32]>() as u32;
    let hs = size_of::<RawHeader>();
    let got = unsafe {
        GetRawInputData(lp as HRAWINPUT, RID_INPUT, buf.as_mut_ptr() as *mut c_void, &mut size, hs as u32)
    };
    let handle = lp as usize as u64;
    if got == u32::MAX || (got as usize) < hs {
        Rec::new("raw").str("type", "error").uint("h", handle).uint("ret", got as u64).emit();
        return;
    }
    let base = buf.as_ptr() as *const u8;
    let header = unsafe { (base as *const RawHeader).read_unaligned() };
    let body = unsafe { base.add(hs) };
    let len = got as usize - hs;
    match header.dw_type {
        0 if len >= size_of::<RawMouse>() => {
            let m = unsafe { (body as *const RawMouse).read_unaligned() };
            Rec::new("raw")
                .str("type", "mouse")
                .uint("h", handle)
                .uint("wparam", wp as u64)
                .uint("device", header.h_device as usize as u64)
                .uint("usflags", m.us_flags as u64)
                .uint("btnflags", m.us_button_flags as u64)
                .int("btndata", m.us_button_data as i16 as i64)
                .int("dx", m.l_last_x as i64)
                .int("dy", m.l_last_y as i64)
                .emit();
        }
        1 if len >= size_of::<RawKeyboard>() => {
            let k = unsafe { (body as *const RawKeyboard).read_unaligned() };
            Rec::new("raw")
                .str("type", "kbd")
                .uint("h", handle)
                .uint("wparam", wp as u64)
                .uint("device", header.h_device as usize as u64)
                .uint("vkey", k.vkey as u64)
                .uint("make", k.make_code as u64)
                .uint("flags", k.flags as u64)
                .boolean("brk", k.flags & 1 != 0)
                .boolean("e0", k.flags & 2 != 0)
                .boolean("e1", k.flags & 4 != 0)
                .uint("message", k.message as u64)
                .emit();
        }
        t => {
            Rec::new("raw").str("type", "other").uint("h", handle).uint("dw_type", t as u64).uint("len", len as u64).emit();
        }
    }
}

/// Handles one message. Some(result) = handled, None = pass to DefWindowProcW.
fn on_message(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    log_message(hwnd, msg, wp, lp);
    match msg {
        WM_TIMER if wp == TIMER_ID => {
            PROBE.with(|p| {
                if let Ok(mut p) = p.try_borrow_mut() {
                    if let Some(p) = p.as_mut() {
                        p.poll();
                    }
                }
            });
            Some(0)
        }
        WM_INPUT => {
            on_raw_input(wp, lp);
            None // DefWindowProc cleans up the raw input buffer
        }
        // Keep DefWindowProc away from Alt/F10: it would enter the modal menu loop and stop
        // the probe from recording.
        WM_SYSKEYDOWN | WM_SYSKEYUP | WM_SYSCHAR | WM_SYSDEADCHAR => Some(0),
        WM_SYSCOMMAND if wp & 0xFFF0 == SC_KEYMENU => Some(0),
        WM_UNICHAR if wp == UNICODE_NOCHAR => Some(1),
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            Some(0)
        }
        _ => None,
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let r = catch_unwind(AssertUnwindSafe(|| on_message(hwnd, msg, wp, lp))).unwrap_or(None);
    match r {
        Some(v) => v,
        None => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

// ---------------------------------------------------------------------------------------------
// Start-up

fn register_raw_input(hwnd: HWND) {
    let devs = [
        RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x02, dwFlags: RIDEV_INPUTSINK, hwndTarget: hwnd },
        RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x06, dwFlags: RIDEV_INPUTSINK, hwndTarget: hwnd },
    ];
    let ok = unsafe {
        RegisterRawInputDevices(devs.as_ptr(), devs.len() as u32, size_of::<RAWINPUTDEVICE>() as u32)
    } != 0;
    let err = if ok { 0 } else { std::io::Error::last_os_error().raw_os_error().unwrap_or(0) };
    Rec::new("init")
        .str("what", "raw_input")
        .boolean("ok", ok)
        .int("error", err as i64)
        .str("devices", "mouse 1/2, keyboard 1/6, RIDEV_INPUTSINK")
        .emit();
}

fn run() -> i32 {
    let hinst = unsafe { GetModuleHandleW(null()) };
    let class = wide("WinseatProbe");
    let title = wide("Winseat Probe");

    let mut wc: WNDCLASSEXW = unsafe { std::mem::zeroed() };
    wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
    wc.style = CS_DBLCLKS;
    wc.lpfnWndProc = Some(wndproc);
    wc.hInstance = hinst;
    wc.hCursor = unsafe { LoadCursorW(null_mut(), IDC_ARROW) };
    wc.hbrBackground = unsafe { GetStockObject(WHITE_BRUSH) };
    wc.lpszClassName = class.as_ptr();
    if unsafe { RegisterClassExW(&wc) } == 0 {
        let e = std::io::Error::last_os_error();
        Rec::new("init").str("what", "error").str("error", &format!("RegisterClassExW: {e}")).emit();
        eprintln!("winseat-probe: RegisterClassExW failed: {e}");
        return 1;
    }

    let style = WS_OVERLAPPEDWINDOW;
    // Out of the owner's way: left of the whole virtual desktop (all monitors), never activated.
    // The test needs a real client area, not a visible one (input and PrintWindow work
    // off-screen). `--onscreen` shows it normally for debugging.
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    let onscreen = ONSCREEN.load(std::sync::atomic::Ordering::Relaxed);
    let mut rc = RECT { left: 0, top: 0, right: CLIENT_W, bottom: CLIENT_H };
    unsafe { AdjustWindowRect(&mut rc, style, 0) };
    let hwnd = unsafe {
        let (x, y) = if onscreen {
            (CW_USEDEFAULT, CW_USEDEFAULT)
        } else {
            use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN};
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN) - (rc.right - rc.left) - 200,
                GetSystemMetrics(SM_YVIRTUALSCREEN),
            )
        };
        CreateWindowExW(
            if onscreen { 0 } else { WS_EX_NOACTIVATE },
            class.as_ptr(),
            title.as_ptr(),
            style,
            x,
            y,
            rc.right - rc.left,
            rc.bottom - rc.top,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        )
    };
    if hwnd.is_null() {
        let e = std::io::Error::last_os_error();
        Rec::new("init").str("what", "error").str("error", &format!("CreateWindowExW: {e}")).emit();
        eprintln!("winseat-probe: CreateWindowExW failed: {e}");
        return 1;
    }
    // Never take the foreground: the test checks that input works without it.
    unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };

    let mut crc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    unsafe { GetClientRect(hwnd, &mut crc) };
    Rec::new("init")
        .str("what", "window")
        .uint("pid", std::process::id() as u64)
        .uint("hwnd", hwnd_u64(hwnd))
        .uint("bits", usize::BITS as u64)
        .int("client_w", (crc.right - crc.left) as i64)
        .int("client_h", (crc.bottom - crc.top) as i64)
        .emit();

    register_raw_input(hwnd);
    let di = di::init(hwnd);
    let di_ok = di.is_some();
    PROBE.with(|p| {
        *p.borrow_mut() = Some(Probe {
            hwnd,
            async_down: [false; 256],
            key_state: [0; 256],
            kb_state: [0; 256],
            cursor: None,
            focus: None,
            di,
        });
    });
    let timer = unsafe { SetTimer(hwnd, TIMER_ID, TIMER_MS, None) };
    Rec::new("init")
        .str("what", "ready")
        .boolean("timer", timer != 0)
        .boolean("dinput", di_ok)
        .str("xinput", "not implemented (TODO)")
        .emit();

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        let r = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
        if r <= 0 {
            break;
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Rec::new("init").str("what", "exit").emit();
    0
}

static ONSCREEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn usage() {
    eprintln!("usage: winseat-probe --out <path.jsonl> [--onscreen]");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut out_path: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                out_path = args.get(i + 1).cloned();
                i += 2;
            }
            "--onscreen" => {
                ONSCREEN.store(true, std::sync::atomic::Ordering::Relaxed);
                i += 1;
            }
            "-h" | "--help" => {
                usage();
                return;
            }
            other => {
                eprintln!("winseat-probe: unknown argument {other:?}");
                usage();
                std::process::exit(2);
            }
        }
    }
    let Some(path) = out_path else {
        usage();
        std::process::exit(2);
    };
    if let Err(e) = out::init(&path) {
        eprintln!("winseat-probe: cannot open {path}: {e}");
        std::process::exit(1);
    }
    std::process::exit(run());
}
