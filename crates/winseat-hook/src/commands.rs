//! Executes protocol commands against the virtual state and posts the matching window messages.

use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::sleep;
use std::time::Duration;

use winseat_proto::{self as proto, Button, Command, Key, MAX_HOLD_MS, Mode, Reply};
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, PostMessageW};

use crate::{hooks, pipe, rawinput, state, window};

const WM_ACTIVATE: u32 = 0x0006;
const WM_ACTIVATEAPP: u32 = 0x001C;
const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_CHAR: u32 = 0x0102;
const WM_SYSKEYDOWN: u32 = 0x0104;
const WM_SYSKEYUP: u32 = 0x0105;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_MOUSEHWHEEL: u32 = 0x020E;
const WA_ACTIVE: usize = 1;

/// Commands that carry typed content (key names, code points): logged by name and count only.
const TYPED_COMMANDS: &[&str] = &["tap", "char", "key_down", "keydown", "key_up", "keyup"];

/// How many typed-content commands this hook has run (the only thing the log says about them).
static TYPED_COUNT: AtomicU64 = AtomicU64::new(0);

/// Parses and executes one line. Never panics outward (caller also guards).
pub fn handle_line(line: &str) -> Reply {
    let line = line.trim();
    let (reply, parsed) = match proto::parse(line) {
        Ok(cmd) => (execute(cmd), true),
        Err(e) => (Reply::err(e.to_string()), false),
    };
    log::info!("pipe: {}", log_text(line, parsed, &reply, &TYPED_COUNT));
    reply
}

/// The log line for one command. Typed content never reaches the log: `tap`, `char`,
/// `key_down`, `key_up` show as the command name and a running count, the reply as `ok` or
/// `err` (a parse error would echo the argument, so its reason is dropped). Everything else is
/// logged as sent.
fn log_text(line: &str, parsed: bool, reply: &Reply, count: &AtomicU64) -> String {
    let name = line.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    if !TYPED_COMMANDS.contains(&name.as_str()) {
        return format!("{line} -> {reply}");
    }
    let n = count.fetch_add(1, Ordering::Relaxed) + 1;
    let outcome = match reply {
        Reply::Ok(_) => "ok".to_string(),
        Reply::Err(r) if parsed => format!("err {r}"),
        Reply::Err(_) => "err (bad arguments)".to_string(),
    };
    format!("{name} (typed command #{n}) -> {outcome}")
}

/// A client that still wants the hook (`attach`, `mode bot|auto`) cancels a deferred detach.
fn cancels_pending_detach(cmd: &Command) -> bool {
    matches!(cmd, Command::Attach | Command::Mode(Mode::Bot | Mode::Auto))
}

fn execute(cmd: Command) -> Reply {
    if cancels_pending_detach(&cmd) {
        let mut s = state::lock();
        if s.detach_pending {
            s.detach_pending = false;
            drop(s);
            log::info!("deferred detach cancelled: a client still uses the hook");
        }
    }
    match cmd {
        Command::Mode(m) => {
            state::update(|s| s.set_mode(m));
            Reply::ok()
        }
        Command::State => {
            let mut st = state::lock().snapshot();
            st.clients = u32::try_from(pipe::clients()).unwrap_or(u32::MAX);
            Reply::ok_with(st.to_string())
        }
        Command::Wake => with_window(wake),
        Command::Detach => detach(pipe::clients()),
        Command::Attach => attach(),
        Command::Set { name, value } => set_option(&name, &value),
        Command::FocusTo(h) => {
            let gave = usize::try_from(h).is_ok_and(window::give_foreground_to);
            Reply::ok_with(format!("gave={}", gave as u8))
        }
        Command::Map(Some(m)) => {
            state::update(|s| s.set_map(Some(m)));
            map_reply()
        }
        Command::Map(None) => map_reply(),
        Command::MapOff => {
            state::update(|s| s.set_map(None));
            map_reply()
        }
        Command::GSync { x, y } => {
            state::update(|s| s.sync_game(x, y));
            gcursor_reply()
        }
        Command::GCursor => gcursor_reply(),
        Command::Click { button: b, hold_ms } => click(b, hold_ms),
        input => with_window(|hwnd| input_command(hwnd, input)),
    }
}

/// Runs `f` on the game window if input can be delivered there.
fn with_window(f: impl FnOnce(usize)) -> Reply {
    let hwnd = {
        let s = state::lock();
        if s.detached {
            return Reply::err("detached");
        }
        if s.hwnd == 0 {
            return Reply::err("game window not found yet");
        }
        s.hwnd
    };
    f(hwnd);
    Reply::ok()
}

fn input_command(hwnd: usize, cmd: Command) {
    match cmd {
        Command::Move { x, y } => move_to(hwnd, x, y),
        Command::Down(b) => button(hwnd, b, true),
        Command::Up(b) => button(hwnd, b, false),
        Command::GMove { x, y } => game_move_to(hwnd, x as f64, y as f64),
        Command::KeyDown(k) => key(hwnd, k, true),
        Command::KeyUp(k) => key(hwnd, k, false),
        Command::Tap { key: k, hold_ms } => {
            key(hwnd, k, true);
            hold(hold_ms);
            key(hwnd, k, false);
        }
        Command::Char(c) => unicode_char(hwnd, c),
        Command::Wheel { delta, horizontal } => wheel(hwnd, delta, horizontal),
        _ => {}
    }
}

/// Posts one Unicode character as WM_CHAR (two messages, high then low surrogate, outside the
/// BMP). PostMessageW: Windows converts wParam for ANSI windows. lParam = repeat 1, scan 0.
/// No key state changes.
fn unicode_char(hwnd: usize, c: char) {
    let post_msgs = {
        let s = state::lock();
        s.is_bot() && s.opts.post_messages
    };
    let mut buf = [0u16; 2];
    let units = c.encode_utf16(&mut buf);
    if !post_msgs {
        // No code point in the log (typed content).
        log::info!("char: not posted (not bot or post_messages off)");
        return;
    }
    for u in units.iter() {
        post(hwnd, WM_CHAR, *u as usize, 1);
    }
}

/// Mouse wheel at the virtual cursor: WM_MOUSEWHEEL / WM_MOUSEHWHEEL (screen coordinates),
/// Raw Input RI_MOUSE_(H)WHEEL, DirectInput lZ + DIMOFS_Z (vertical only).
fn wheel(hwnd: usize, delta: i32, horizontal: bool) {
    let d = delta.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
    if d == 0 {
        return;
    }
    let (x, y, mk, post_msgs) = state::update(|s| {
        if !horizontal {
            s.add_wheel(d as i32);
        }
        (s.x, s.y, s.mk_flags(), s.is_bot() && s.opts.post_messages)
    });
    if post_msgs {
        let mut pt = POINT { x, y };
        unsafe { ClientToScreen(hwnd as HWND, &mut pt) };
        let msg = if horizontal { WM_MOUSEHWHEEL } else { WM_MOUSEWHEEL };
        let wp = (mk & 0xFFFF) | ((d as u16 as usize) << 16);
        post(hwnd, msg, wp, make_lparam(pt.x, pt.y));
    }
    rawinput::send_wheel(d, horizontal);
}

fn hold(ms: u32) {
    sleep(Duration::from_millis(ms.min(MAX_HOLD_MS) as u64));
}

/// Posts a virtual message and remembers it so the window proc lets it through in bot mode.
fn post(hwnd: usize, msg: u32, wp: usize, lp: isize) {
    state::lock().add_pending(msg, wp, lp);
    let ok = unsafe { PostMessageW(hwnd as HWND, msg, wp, lp) } != 0;
    if !ok {
        state::lock().take_pending(msg, wp, lp);
    }
}

fn make_lparam(x: i32, y: i32) -> isize {
    (((y as u16 as u32) << 16) | (x as u16 as u32)) as isize
}

fn client_size(hwnd: usize) -> (i32, i32) {
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    unsafe { GetClientRect(hwnd as HWND, &mut rc) };
    (rc.right - rc.left, rc.bottom - rc.top)
}

/// `move x y` (client pixels): DirectInput gets the motion that brings the game's cursor to the
/// matching game point, measured from where the game's cursor really is.
fn move_to(hwnd: usize, x: i32, y: i32) {
    let (cw, ch) = client_size(hwnd);
    let target = state::lock().client_to_game(x, y, cw, ch);
    move_both(hwnd, x, y, target);
}

/// `gmove x y` (game pixels).
fn game_move_to(hwnd: usize, gx: f64, gy: f64) {
    let (cw, ch) = client_size(hwnd);
    let (x, y) = state::lock().game_to_client(gx, gy, cw, ch);
    move_both(hwnd, x, y, (gx, gy));
}

/// Moves the virtual cursor to client (x, y) and the game's cursor to game point `target`.
fn move_both(hwnd: usize, x: i32, y: i32, target: (f64, f64)) {
    let (dx, dy, mk, post_msgs) = state::update(|s| {
        let (dx, dy) = (x - s.x, y - s.y);
        // Only while the agent has the game: the person's own motion moves it otherwise, and
        // queued motion would make the cursor jump at the hand-back.
        if s.is_bot() {
            s.motion_to_game(target.0, target.1);
        }
        s.x = x;
        s.y = y;
        (dx, dy, s.mk_flags(), s.is_bot() && s.opts.post_messages)
    });
    if post_msgs {
        post(hwnd, WM_MOUSEMOVE, mk, make_lparam(x, y));
    }
    rawinput::send_mouse(dx, dy, 0);
}

/// `click` / `gclick`: press, hold, release. For games that read the mouse through
/// DirectInput, each step also waits (up to 300 ms) until the game has read it, so a click is
/// not lost while the game is busy; the reply then says `delivered`.
fn click(b: Button, hold_ms: u32) -> Reply {
    let hwnd = {
        let s = state::lock();
        if s.detached {
            return Reply::err("detached");
        }
        if s.hwnd == 0 {
            return Reply::err("game window not found yet");
        }
        s.hwnd
    };
    let r0 = state::lock().di_reads;
    button(hwnd, b, true);
    hold(hold_ms);
    let down_read = wait_read(r0);
    let r1 = state::lock().di_reads;
    button(hwnd, b, false);
    let up_read = wait_read(r1);
    if down_read && up_read { Reply::ok_with("delivered") } else { Reply::ok() }
}

/// Waits until the game made a DirectInput mouse read after `since` (only for games that
/// read it at all and while the agent has the game). True when it did.
fn wait_read(since: u32) -> bool {
    const MAX: Duration = Duration::from_millis(300);
    let reads_at_all = |s: &state::State| s.di_reads != 0 && s.is_bot();
    if !reads_at_all(&state::lock()) {
        return false;
    }
    let start = std::time::Instant::now();
    loop {
        if state::lock().di_reads != since {
            return true;
        }
        if start.elapsed() >= MAX {
            return false;
        }
        sleep(Duration::from_millis(2));
    }
}

/// `map` reply: `off <client_w> <client_h>` or
/// `<game_w> <game_h> <client_w> <client_h> <scale> <off_x> <off_y> <gain_percent>`.
fn map_reply() -> Reply {
    let (map, hwnd) = {
        let s = state::lock();
        (s.map, s.hwnd)
    };
    let (cw, ch) = if hwnd != 0 { client_size(hwnd) } else { (0, 0) };
    match map {
        None => Reply::ok_with(format!("off {cw} {ch}")),
        Some(m) => {
            let (k, ox, oy) = if cw > 0 && ch > 0 { state::fit(m, cw, ch) } else { (1.0, 0.0, 0.0) };
            Reply::ok_with(format!("{} {} {cw} {ch} {k:.4} {ox:.1} {oy:.1} {}", m.w, m.h, m.gain_pct))
        }
    }
}

/// `gcursor` reply: `<x> <y>` in game pixels.
fn gcursor_reply() -> Reply {
    let s = state::lock();
    if !s.g_known {
        return Reply::err("game cursor unknown yet (send map, gsync or a move first)");
    }
    Reply::ok_with(format!("{} {}", s.gx.round() as i32, s.gy.round() as i32))
}

fn button(hwnd: usize, b: Button, down: bool) {
    let (x, y, mk, post_msgs) = state::update(|s| {
        s.set_button(b, down);
        (s.x, s.y, s.mk_flags(), s.is_bot() && s.opts.post_messages)
    });
    let dbl = down && is_double_click(hwnd, b, x, y);
    let msg = match (b, down) {
        (Button::Left, true) if dbl => 0x0203,
        (Button::Right, true) if dbl => 0x0206,
        (Button::Middle, true) if dbl => 0x0209,
        (Button::Left, true) => 0x0201,
        (Button::Left, false) => 0x0202,
        (Button::Right, true) => 0x0204,
        (Button::Right, false) => 0x0205,
        (Button::Middle, true) => 0x0207,
        (Button::Middle, false) => 0x0208,
    };
    if post_msgs {
        post(hwnd, msg, mk, make_lparam(x, y));
    }
    // RI_MOUSE_{LEFT,RIGHT,MIDDLE}_BUTTON_{DOWN,UP}
    let up_shift: u32 = if down { 0 } else { 1 };
    let flag: u16 = 1u16 << (b.index() as u32 * 2 + up_shift);
    rawinput::send_mouse(0, 0, flag);
}

/// Last button press (button, time, x, y) for double-click detection.
static LAST_PRESS: std::sync::Mutex<Option<(Button, std::time::Instant, i32, i32)>> =
    std::sync::Mutex::new(None);

/// Windows builds WM_xBUTTONDBLCLK from real input only, never from posted messages, so the
/// hook does it: a second press of the same button within the double-click time and box, on a
/// window whose class has CS_DBLCLKS.
fn is_double_click(hwnd: usize, b: Button, x: i32, y: i32) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXDOUBLECLK, SM_CYDOUBLECLK};
    const CS_DBLCLKS: usize = 0x0008;
    let now = std::time::Instant::now();
    let mut last = LAST_PRESS.lock().unwrap_or_else(|e| e.into_inner());
    let prev = last.replace((b, now, x, y));
    let Some((pb, pt, px, py)) = prev else { return false };
    let (ms, cx, cy) = unsafe {
        (GetDoubleClickTime(), GetSystemMetrics(SM_CXDOUBLECLK), GetSystemMetrics(SM_CYDOUBLECLK))
    };
    let hit = pb == b
        && now.duration_since(pt).as_millis() <= ms as u128
        && (x - px).abs() <= cx / 2
        && (y - py).abs() <= cy / 2;
    if hit && class_style(hwnd) & CS_DBLCLKS != 0 {
        *last = None; // a third press starts a new pair, as in Windows
        true
    } else {
        false
    }
}

#[cfg(target_pointer_width = "64")]
fn class_style(hwnd: usize) -> usize {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GCL_STYLE, GetClassLongPtrW};
    unsafe { GetClassLongPtrW(hwnd as HWND, GCL_STYLE) as usize }
}

#[cfg(target_pointer_width = "32")]
fn class_style(hwnd: usize) -> usize {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GCL_STYLE, GetClassLongW};
    unsafe { GetClassLongW(hwnd as HWND, GCL_STYLE) as usize }
}

fn key(hwnd: usize, k: Key, down: bool) {
    let (was_down, alt, ctrl, shift, post_msgs, post_char) = state::update(|s| {
        let was = s.set_key(k, down);
        (
            was,
            s.key_down(0x12),
            s.key_down(0x11),
            s.key_down(0x10),
            s.is_bot() && s.opts.post_messages,
            s.opts.post_char,
        )
    });
    // Alt and F10 arrive as WM_SYSKEY* from real keyboards.
    let is_alt = matches!(k.vk, 0x12 | 0xA4 | 0xA5 | 0x79);
    let sys = (alt && !ctrl) || is_alt;
    let msg = match (down, sys) {
        (true, false) => WM_KEYDOWN,
        (false, false) => WM_KEYUP,
        (true, true) => WM_SYSKEYDOWN,
        (false, true) => WM_SYSKEYUP,
    };
    let mut lp: u32 = 1 | ((k.scan_code() as u32) << 16);
    if k.extended() {
        lp |= 1 << 24;
    }
    if alt {
        lp |= 1 << 29;
    }
    if was_down || !down {
        lp |= 1 << 30;
    }
    if !down {
        lp |= 1 << 31;
    }
    let lp = lp as isize;
    if post_msgs && k.vk != 0 {
        let ch = if down && post_char && !ctrl && !alt { char_for(k.vk, shift) } else { None };
        if ch.is_some() {
            // Before posting: the app may translate the WM_KEYDOWN right away.
            crate::keyboard::note_own_keydown(hwnd, k.vk as usize, lp);
        }
        post(hwnd, msg, k.vk as usize, lp);
        if let Some(c) = ch {
            post(hwnd, WM_CHAR, c as usize, lp);
        }
    }
    if k.vk != 0 || k.dik != 0 {
        rawinput::send_key(k.scan_code(), k.extended(), k.vk, down, msg);
    }
}

/// Character for a printable key (US layout).
fn char_for(vk: u8, shift: bool) -> Option<u8> {
    let pick = |a: u8, b: u8| Some(if shift { b } else { a });
    match vk {
        0x41..=0x5A => pick(vk + 32, vk),
        0x30..=0x39 => pick(vk, b")!@#$%^&*("[(vk - 0x30) as usize]),
        0x20 => Some(b' '),
        0x0D => Some(b'\r'),
        0x09 => Some(b'\t'),
        0x08 => Some(0x08),
        0x1B => Some(0x1B),
        0xBD => pick(b'-', b'_'),
        0xBB => pick(b'=', b'+'),
        0xDB => pick(b'[', b'{'),
        0xDD => pick(b']', b'}'),
        0xBA => pick(b';', b':'),
        0xDE => pick(b'\'', b'"'),
        0xC0 => pick(b'`', b'~'),
        0xDC => pick(b'\\', b'|'),
        0xBC => pick(b',', b'<'),
        0xBE => pick(b'.', b'>'),
        0xBF => pick(b'/', b'?'),
        0x60..=0x69 => Some(b'0' + (vk - 0x60)),
        0x6A => Some(b'*'),
        0x6B => Some(b'+'),
        0x6D => Some(b'-'),
        0x6E => Some(b'.'),
        0x6F => Some(b'/'),
        _ => None,
    }
}

/// Delivers activation so games that pause while inactive resume.
pub fn wake(hwnd: usize) {
    unsafe {
        PostMessageW(hwnd as HWND, WM_ACTIVATEAPP, 1, 0);
        PostMessageW(hwnd as HWND, WM_ACTIVATE, WA_ACTIVE, 0);
    }
}

/// `detach` while `clients` pipe clients are connected (the sender included): how many others
/// still use the hook, when the detach must wait for them (None = detach now). Each MCP session
/// runs its own winseatd, so one leaving must not take the app from another.
fn detach_deferred(clients: usize) -> Option<usize> {
    let others = clients.saturating_sub(1);
    (others > 0).then_some(others)
}

/// Releases every key and button the virtual state holds, the way `key_up` / `up` would (call
/// it while still in bot mode, so the app sees the ups). Returns (keys, buttons) released.
pub fn release_all() -> (usize, usize) {
    let (keys, buttons, hwnd) = {
        let s = state::lock();
        let (k, b) = s.held();
        (k, b, if s.detached { 0 } else { s.hwnd })
    };
    let n = (keys.len(), buttons.len());
    if hwnd == 0 {
        // No window to tell: just forget them.
        return forget_held();
    }
    for k in keys {
        key(hwnd, k, false);
    }
    for b in buttons {
        button(hwnd, b, false);
    }
    n
}

/// Clears every held key and button in the virtual state without posting anything (for when
/// the window proc would not let virtual messages through). Returns (keys, buttons).
pub fn forget_held() -> (usize, usize) {
    state::update(|s| s.forget_held())
}

fn detach(clients: usize) -> Reply {
    if let Some(others) = detach_deferred(clients) {
        // Done by the pipe when the last client leaves (unless someone attaches again).
        state::lock().detach_pending = true;
        log::info!("detach deferred: {others} other client(s) still connected");
        return Reply::ok();
    }
    detach_now();
    Reply::ok()
}

/// The real detach: human mode, hooks off, the original window proc back.
pub fn detach_now() {
    state::update(|s| {
        s.set_mode(Mode::Human);
        s.detached = true;
        s.detach_pending = false;
    });
    hooks::set_all_enabled(false);
    let restored = window::unsubclass();
    log::info!("detached (window proc restored: {restored})");
}

fn attach() -> Reply {
    hooks::set_all_enabled(true);
    let sub = window::resubclass();
    state::update(|s| {
        s.detached = false;
        s.detach_pending = false;
    });
    log::info!("attached (window subclassed: {sub})");
    Reply::ok()
}

fn set_option(name: &str, value: &str) -> Reply {
    let Some(v) = proto::parse_bool(value) else {
        return Reply::err(format!("bad value '{value}' (0/1)"));
    };
    let mut s = state::lock();
    match name {
        "post_messages" => s.opts.post_messages = v,
        "post_char" => s.opts.post_char = v,
        "raw_input" => s.opts.raw_input = v,
        _ => return Reply::err(format!("unknown option '{name}' (post_messages, post_char, raw_input)")),
    }
    Reply::ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_content_is_not_logged() {
        let count = AtomicU64::new(0);
        let ok = Reply::ok();
        let t = log_text("tap a 120", true, &ok, &count);
        assert_eq!(t, "tap (typed command #1) -> ok");
        let t = log_text("CHAR U+05E9", true, &ok, &count);
        assert_eq!(t, "char (typed command #2) -> ok");
        assert!(!t.contains("05E9"));
        let t = log_text("key_down shift", true, &Reply::err("game window not found yet"), &count);
        assert_eq!(t, "key_down (typed command #3) -> err game window not found yet");
        // A parse error would echo the key name: reason dropped.
        let t = log_text("key_up secretkey", false, &Reply::err("unknown key 'secretkey'"), &count);
        assert_eq!(t, "key_up (typed command #4) -> err (bad arguments)");
        assert!(!log_text("keyup q", true, &ok, &count).contains(" q"));
        assert!(!log_text("keydown q", true, &ok, &count).contains(" q"));
        // Everything else as before.
        assert_eq!(log_text("move 10 20", true, &ok, &count), "move 10 20 -> ok");
        assert_eq!(log_text("mode bot", true, &ok, &count), "mode bot -> ok");
        assert_eq!(log_text("state", true, &Reply::ok_with("mode=bot"), &count), "state -> ok mode=bot");
        assert_eq!(count.load(Ordering::Relaxed), 6);
    }

    #[test]
    fn detach_waits_for_other_clients() {
        // Only the sender (or a count of 0 if it is somehow not counted): detach now.
        assert_eq!(detach_deferred(0), None);
        assert_eq!(detach_deferred(1), None);
        // Another winseatd still uses the hook: deferred.
        assert_eq!(detach_deferred(2), Some(1));
        assert_eq!(detach_deferred(4), Some(3));
    }

    #[test]
    fn who_cancels_a_deferred_detach() {
        assert!(cancels_pending_detach(&Command::Attach));
        assert!(cancels_pending_detach(&Command::Mode(Mode::Bot)));
        assert!(cancels_pending_detach(&Command::Mode(Mode::Auto)));
        assert!(!cancels_pending_detach(&Command::Mode(Mode::Human)));
        assert!(!cancels_pending_detach(&Command::Detach));
        assert!(!cancels_pending_detach(&Command::State));
    }
}
