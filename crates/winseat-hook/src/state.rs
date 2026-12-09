//! Virtual input state behind one Mutex, plus lock-free flags read by every hook.
//!
//! Rule: never call a hooked API or a window procedure while holding the lock
//! (std Mutex is not reentrant). Copy what you need out, unlock, then call.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};

use winseat_proto::{Button, GameMap, Key, Mode, StateInfo};
use windows_sys::Win32::System::SystemInformation::GetTickCount;

// DirectInput mouse offsets (DIMOFS_*).
pub const DIMOFS_X: u32 = 0;
pub const DIMOFS_Y: u32 = 4;
pub const DIMOFS_Z: u32 = 8;
pub const DIMOFS_BUTTON0: u32 = 12;
const WM_CHAR: u32 = 0x0102;

const MAX_DI_EVENTS: usize = 256;
const MAX_PENDING: usize = 256;
const MAX_RAW: usize = 128;
/// Fake HRAWINPUT handles: RAW_TAG | counter (16 bits).
pub const RAW_TAG: usize = 0x7E5A_0000;

/// One buffered DirectInput event (DIDEVICEOBJECTDATA without uAppData).
#[derive(Clone, Copy, Debug)]
pub struct DiEvent {
    pub ofs: u32,
    pub data: u32,
    pub time: u32,
    pub seq: u32,
}

/// A synthesized raw-input record served by the GetRawInputData hook.
#[derive(Clone, Copy, Debug)]
pub enum RawEvent {
    /// `button_data`: usButtonData (wheel delta as a signed 16-bit value for RI_MOUSE_*WHEEL).
    Mouse { dx: i32, dy: i32, button_flags: u16, button_data: u16 },
    Keyboard { make: u16, flags: u16, vk: u16, message: u32 },
}

/// Per-game options (`set <name> <value>`).
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Also post WM_MOUSEMOVE / WM_xBUTTON* / WM_KEY* for virtual input.
    pub post_messages: bool,
    /// Also post WM_CHAR for printable keys.
    pub post_char: bool,
    /// Feed virtual input as WM_INPUT when the game registered raw input.
    pub raw_input: bool,
}

pub struct State {
    pub mode: Mode,
    /// Auto mode only: the owner currently has the game.
    pub auto_human: bool,
    pub detached: bool,
    /// A `detach` came while other clients were connected: done when the last one leaves.
    pub detach_pending: bool,
    pub hwnd: usize,
    /// Virtual cursor, client coordinates of `hwnd`.
    pub x: i32,
    pub y: i32,
    /// Button bits: left=1, right=2, middle=4.
    pub buttons: u8,
    /// Per VK: 0x80 = down, 0x01 = toggled (like GetKeyboardState).
    pub vk: [u8; 256],
    /// Per VK: pressed since the last GetAsyncKeyState call.
    pub vk_pressed: [u8; 256],
    /// Per DIK: 0x80 = down.
    pub dik: [u8; 256],
    pub mouse_events: VecDeque<DiEvent>,
    pub key_events: VecDeque<DiEvent>,
    /// Virtual position last reported through DirectInput GetDeviceState (for deltas).
    pub di_last_x: i32,
    pub di_last_y: i32,
    /// Vertical wheel delta not yet reported through DirectInput GetDeviceState (lZ).
    pub di_wheel: i32,
    /// Game coordinates (`map`): the game's logical size and mouse gain; None = 1:1 client px.
    pub map: Option<GameMap>,
    /// Where the game's cursor is, in game units: everything it read through DirectInput
    /// motion, ours and the person's. Virtual moves send the difference to this point, so a
    /// hand-over between the person and the agent never makes the cursor jump.
    pub gx: f64,
    pub gy: f64,
    pub g_known: bool,
    /// Rounding remainder of motion not sent yet (game gain != 100 %).
    g_frac_x: f64,
    g_frac_y: f64,
    /// Motion (DirectInput units) not yet reported through GetDeviceState (lX/lY).
    di_pdx: i32,
    di_pdy: i32,
    /// Mouse reads the game made through DirectInput while virtual input was on (delivery ack).
    pub di_reads: u32,
    pub seq: u32,
    /// Virtual window messages posted but not yet seen by the window proc.
    pub pending: VecDeque<(u32, usize, isize)>,
    pub raw: VecDeque<(usize, RawEvent)>,
    pub raw_counter: u32,
    pub opts: Options,
}

impl State {
    const fn new() -> Self {
        State {
            mode: Mode::Auto,
            auto_human: false,
            detached: false,
            detach_pending: false,
            hwnd: 0,
            x: 0,
            y: 0,
            buttons: 0,
            vk: [0; 256],
            vk_pressed: [0; 256],
            dik: [0; 256],
            mouse_events: VecDeque::new(),
            key_events: VecDeque::new(),
            di_last_x: 0,
            di_last_y: 0,
            di_wheel: 0,
            map: None,
            gx: 0.0,
            gy: 0.0,
            g_known: false,
            g_frac_x: 0.0,
            g_frac_y: 0.0,
            di_pdx: 0,
            di_pdy: 0,
            di_reads: 0,
            seq: 0,
            pending: VecDeque::new(),
            raw: VecDeque::new(),
            raw_counter: 0,
            opts: Options { post_messages: true, post_char: true, raw_input: true },
        }
    }

    /// The agent owns the app (by mode alone, whether or not the game window is known yet).
    /// Guards that protect the person's desktop (real cursor, clip, foreground) use this, so
    /// nothing leaks while the window is being re-created.
    pub fn agent_mode(&self) -> bool {
        !self.detached
            && match self.mode {
                Mode::Bot => true,
                Mode::Human => false,
                Mode::Auto => !self.auto_human,
            }
    }

    /// Effective bot: the agent owns the app AND its window is known, so virtual input can be
    /// delivered to it (input, Raw Input, DirectInput, focus faking).
    pub fn is_bot(&self) -> bool {
        self.agent_mode() && self.hwnd != 0
    }

    pub fn set_mode(&mut self, m: Mode) {
        self.mode = m;
        self.auto_human = false;
    }

    pub fn key_down(&self, vk: u8) -> bool {
        self.vk[vk as usize] & 0x80 != 0
    }

    fn set_vk_raw(&mut self, vk: usize, down: bool) {
        if down {
            if self.vk[vk] & 0x80 == 0 {
                self.vk[vk] ^= 0x01;
                self.vk_pressed[vk] = 1;
            }
            self.vk[vk] |= 0x80;
        } else {
            self.vk[vk] &= !0x80;
        }
    }

    /// Sets a VK and keeps generic/left/right modifier pairs consistent.
    fn set_vk(&mut self, vk: usize, down: bool) {
        self.set_vk_raw(vk, down);
        let generic = match vk {
            0x10 => return self.set_vk_raw(0xA0, down),
            0x11 => return self.set_vk_raw(0xA2, down),
            0x12 => return self.set_vk_raw(0xA4, down),
            0xA0 | 0xA1 => (0x10, 0xA0, 0xA1),
            0xA2 | 0xA3 => (0x11, 0xA2, 0xA3),
            0xA4 | 0xA5 => (0x12, 0xA4, 0xA5),
            _ => return,
        };
        let (g, l, r) = generic;
        let d = self.vk[l] & 0x80 != 0 || self.vk[r] & 0x80 != 0;
        self.set_vk_raw(g, d);
    }

    /// Updates VK + DIK tables and queues a buffered DI event. Returns the previous VK state.
    pub fn set_key(&mut self, key: Key, down: bool) -> bool {
        let was = key.vk != 0 && self.key_down(key.vk);
        if key.vk != 0 {
            self.set_vk(key.vk as usize, down);
        }
        if key.dik != 0 {
            let v = if down { 0x80 } else { 0 };
            let changed = self.dik[key.dik as usize] != v;
            self.dik[key.dik as usize] = v;
            if changed {
                self.push_event(false, key.dik as u32, v as u32);
            }
        }
        was
    }

    pub fn set_button(&mut self, b: Button, down: bool) {
        if down {
            self.buttons |= b.bit();
        } else {
            self.buttons &= !b.bit();
        }
        self.set_vk_raw(b.vk() as usize, down);
        self.push_mouse_event(DIMOFS_BUTTON0 + b.index() as u32, if down { 0x80 } else { 0 });
    }

    /// Keys and buttons held down in the virtual state, to release them. Keys by DIK where they
    /// have one, else by VK; the generic Shift/Ctrl/Alt VKs (set along with their left/right
    /// key) and the mouse-button VKs are not listed as keys.
    pub fn held(&self) -> (Vec<Key>, Vec<Button>) {
        let mut keys: Vec<Key> =
            (1..=255u8).filter(|d| self.dik[*d as usize] & 0x80 != 0).map(Key::from_dik).collect();
        for vk in 1..=255u8 {
            if self.vk[vk as usize] & 0x80 == 0 || matches!(vk, 0x01..=0x06 | 0x10..=0x12) {
                continue;
            }
            let k = Key::from_vk(vk);
            if k.dik != 0 && self.dik[k.dik as usize] & 0x80 != 0 {
                continue; // released with its DIK above
            }
            keys.push(Key { vk, dik: 0 });
        }
        let buttons = [Button::Left, Button::Right, Button::Middle]
            .into_iter()
            .filter(|b| self.buttons & b.bit() != 0)
            .collect();
        (keys, buttons)
    }

    /// Lets go of everything [`State::held`] lists in the virtual state only (no messages are
    /// posted). Returns (keys, buttons) released.
    pub fn forget_held(&mut self) -> (usize, usize) {
        let (keys, buttons) = self.held();
        for k in &keys {
            self.set_key(*k, false);
        }
        for b in &buttons {
            self.set_button(*b, false);
        }
        (keys.len(), buttons.len())
    }

    /// Anything held down in the virtual state.
    pub fn holds_any(&self) -> bool {
        let (keys, buttons) = self.held();
        !keys.is_empty() || !buttons.is_empty()
    }

    /// MK_* flags for mouse messages.
    pub fn mk_flags(&self) -> usize {
        let mut mk = 0;
        if self.buttons & 1 != 0 {
            mk |= 0x0001; // MK_LBUTTON
        }
        if self.buttons & 2 != 0 {
            mk |= 0x0002; // MK_RBUTTON
        }
        if self.key_down(0x10) {
            mk |= 0x0004; // MK_SHIFT
        }
        if self.key_down(0x11) {
            mk |= 0x0008; // MK_CONTROL
        }
        if self.buttons & 4 != 0 {
            mk |= 0x0010; // MK_MBUTTON
        }
        mk
    }

    /// Queues a buffered DI event for the mouse or the keyboard (oldest dropped when full).
    fn push_event(&mut self, mouse: bool, ofs: u32, data: u32) {
        self.seq = self.seq.wrapping_add(1);
        let e = DiEvent { ofs, data, time: unsafe { GetTickCount() }, seq: self.seq };
        let q = if mouse { &mut self.mouse_events } else { &mut self.key_events };
        if q.len() >= MAX_DI_EVENTS {
            q.pop_front();
        }
        q.push_back(e);
    }

    pub fn push_mouse_event(&mut self, ofs: u32, data: u32) {
        self.push_event(true, ofs, data);
    }

    /// Takes (or peeks) up to `max` buffered DI events for the mouse or the keyboard.
    pub fn take_di_events(&mut self, mouse: bool, max: usize, peek: bool) -> Vec<DiEvent> {
        let q = if mouse { &mut self.mouse_events } else { &mut self.key_events };
        let n = max.min(q.len());
        if peek {
            q.iter().take(n).copied().collect()
        } else {
            q.drain(..n).collect()
        }
    }

    /// Mouse delta since the last DirectInput GetDeviceState.
    pub fn take_di_delta(&mut self) -> (i32, i32) {
        let d = (std::mem::take(&mut self.di_pdx), std::mem::take(&mut self.di_pdy));
        self.di_last_x = self.x;
        self.di_last_y = self.y;
        d
    }

    /// Vertical wheel motion: accumulates lZ for GetDeviceState and queues a DIMOFS_Z event.
    pub fn add_wheel(&mut self, delta: i32) {
        self.di_wheel = self.di_wheel.saturating_add(delta);
        self.push_mouse_event(DIMOFS_Z, delta as u32);
    }

    /// Wheel delta since the last DirectInput GetDeviceState (lZ).
    pub fn take_di_wheel(&mut self) -> i32 {
        std::mem::take(&mut self.di_wheel)
    }

    fn gain(&self) -> f64 {
        self.map.map_or(1.0, |m| m.gain_pct as f64 / 100.0)
    }

    /// Keeps the tracked game cursor inside the game picture (games clamp their cursor too).
    fn clamp_g(&mut self) {
        if let Some(m) = self.map {
            self.gx = self.gx.clamp(0.0, (m.w - 1) as f64);
            self.gy = self.gy.clamp(0.0, (m.h - 1) as f64);
        }
    }

    /// Client point → game point (the picture is fitted into the client area keeping its
    /// aspect, centered). Without `map`: the same numbers.
    pub fn client_to_game(&self, x: i32, y: i32, cw: i32, ch: i32) -> (f64, f64) {
        match self.map {
            Some(m) if cw > 0 && ch > 0 => {
                let (k, ox, oy) = fit(m, cw, ch);
                ((x as f64 - ox) / k, (y as f64 - oy) / k)
            }
            _ => (x as f64, y as f64),
        }
    }

    /// Game point → client point (inverse of [`State::client_to_game`]).
    pub fn game_to_client(&self, gx: f64, gy: f64, cw: i32, ch: i32) -> (i32, i32) {
        match self.map {
            Some(m) if cw > 0 && ch > 0 => {
                let (k, ox, oy) = fit(m, cw, ch);
                ((gx * k + ox).round() as i32, (gy * k + oy).round() as i32)
            }
            _ => (gx.round() as i32, gy.round() as i32),
        }
    }

    /// Sets the game mapping; the tracked cursor starts at the picture's center (`gsync` can
    /// correct it).
    pub fn set_map(&mut self, m: Option<GameMap>) {
        self.map = m;
        if let Some(m) = m {
            self.gx = (m.w / 2) as f64;
            self.gy = (m.h / 2) as f64;
        } else {
            self.gx = self.x as f64;
            self.gy = self.y as f64;
        }
        self.g_known = true;
        self.g_frac_x = 0.0;
        self.g_frac_y = 0.0;
    }

    /// The game's cursor is really at (x, y) game pixels.
    pub fn sync_game(&mut self, x: i32, y: i32) {
        self.gx = x as f64;
        self.gy = y as f64;
        self.g_known = true;
        self.clamp_g();
    }

    /// Virtual motion that brings the game's cursor to game point (tx, ty): queued for
    /// DirectInput (state and buffered data) in the game's motion units. Returns the motion.
    pub fn motion_to_game(&mut self, tx: f64, ty: f64) -> (i32, i32) {
        if !self.g_known {
            // Before any map or sync: start where the virtual cursor is (the old behaviour).
            self.gx = self.x as f64;
            self.gy = self.y as f64;
            self.g_known = true;
        }
        let (tx, ty) = match self.map {
            Some(m) => (tx.clamp(0.0, (m.w - 1) as f64), ty.clamp(0.0, (m.h - 1) as f64)),
            None => (tx, ty),
        };
        let g = self.gain();
        let wx = (tx - self.gx) / g + self.g_frac_x;
        let wy = (ty - self.gy) / g + self.g_frac_y;
        let (dx, dy) = (wx.round() as i32, wy.round() as i32);
        self.g_frac_x = wx - dx as f64;
        self.g_frac_y = wy - dy as f64;
        self.gx += dx as f64 * g;
        self.gy += dy as f64 * g;
        self.clamp_g();
        self.di_pdx = self.di_pdx.saturating_add(dx);
        self.di_pdy = self.di_pdy.saturating_add(dy);
        if dx != 0 {
            self.push_mouse_event(DIMOFS_X, dx as u32);
        }
        if dy != 0 {
            self.push_mouse_event(DIMOFS_Y, dy as u32);
        }
        (dx, dy)
    }

    /// While the person has the game (and `map` is set): the motion, in the game's units, that
    /// puts the game's cursor right under the person's real pointer at client (x, y). Their
    /// pointer has acceleration and DPI scaling, the raw mouse motion does not, so following the
    /// raw motion lets the two cursors drift apart. None without `map`.
    pub fn follow_motion(&self, x: i32, y: i32, cw: i32, ch: i32) -> Option<(i32, i32)> {
        let m = self.map?;
        if !self.g_known || cw <= 0 || ch <= 0 {
            return None;
        }
        let (tx, ty) = self.client_to_game(x, y, cw, ch);
        let tx = tx.clamp(0.0, (m.w - 1) as f64);
        let ty = ty.clamp(0.0, (m.h - 1) as f64);
        let g = self.gain();
        Some((((tx - self.gx) / g).round() as i32, ((ty - self.gy) / g).round() as i32))
    }

    /// Real motion the game read while the person had it: keep the tracked cursor in step.
    pub fn track_real(&mut self, dx: i32, dy: i32) {
        if !self.g_known {
            return;
        }
        let g = self.gain();
        self.gx += dx as f64 * g;
        self.gy += dy as f64 * g;
        self.clamp_g();
    }

    /// Moves the virtual cursor without generating DirectInput motion (game's SetCursorPos).
    pub fn warp(&mut self, x: i32, y: i32) {
        self.di_last_x += x - self.x;
        self.di_last_y += y - self.y;
        self.x = x;
        self.y = y;
    }

    pub fn add_pending(&mut self, msg: u32, wp: usize, lp: isize) {
        if self.pending.len() >= MAX_PENDING {
            self.pending.pop_front();
        }
        self.pending.push_back((msg, wp, lp));
    }

    /// True (and forgets it) if this message was posted by us.
    /// An ANSI window gets our WM_CHAR converted to its code page (or '?'), so an unmatched
    /// WM_CHAR also matches the oldest pending non-ASCII WM_CHAR with the same lParam.
    pub fn take_pending(&mut self, msg: u32, wp: usize, lp: isize) -> bool {
        let exact = self.pending.iter().position(|p| *p == (msg, wp, lp));
        let found = exact.or_else(|| {
            if msg != WM_CHAR {
                return None;
            }
            self.pending.iter().position(|p| p.0 == WM_CHAR && p.2 == lp && p.1 >= 0x80)
        });
        match found {
            Some(i) => {
                self.pending.remove(i);
                true
            }
            None => false,
        }
    }

    /// Stores a synthesized raw-input record; returns its fake HRAWINPUT.
    pub fn add_raw(&mut self, ev: RawEvent) -> usize {
        self.raw_counter = self.raw_counter.wrapping_add(1);
        let h = RAW_TAG | (self.raw_counter as usize & 0xFFFF);
        self.raw.retain(|r| r.0 != h);
        if self.raw.len() >= MAX_RAW {
            self.raw.pop_front();
        }
        self.raw.push_back((h, ev));
        h
    }

    pub fn find_raw(&self, h: usize) -> Option<RawEvent> {
        if h & !0xFFFF != RAW_TAG {
            return None;
        }
        self.raw.iter().find(|r| r.0 == h).map(|r| r.1)
    }

    /// GetAsyncKeyState semantics from the virtual table.
    pub fn async_key_state(&mut self, vk: i32) -> i16 {
        if !(0..256).contains(&vk) {
            return 0;
        }
        let i = vk as usize;
        let mut r: u16 = 0;
        if self.vk[i] & 0x80 != 0 {
            r |= 0x8000;
        }
        if self.vk_pressed[i] != 0 {
            r |= 0x0001;
            self.vk_pressed[i] = 0;
        }
        r as i16
    }

    /// GetKeyState semantics from the virtual table.
    pub fn key_state(&self, vk: i32) -> i16 {
        if !(0..256).contains(&vk) {
            return 0;
        }
        let v = self.vk[vk as usize];
        let mut r: u16 = if v & 0x80 != 0 { 0xFF80 } else { 0 };
        r |= (v & 0x01) as u16;
        r as i16
    }

    pub fn clear_di_queues(&mut self) {
        self.mouse_events.clear();
        self.key_events.clear();
        self.di_wheel = 0;
        self.di_last_x = self.x;
        self.di_last_y = self.y;
    }

    pub fn snapshot(&self) -> StateInfo {
        StateInfo {
            mode: self.mode,
            x: self.x,
            y: self.y,
            buttons: self.buttons,
            focus_lock: self.is_bot(),
            hwnd: self.hwnd as u64,
            // Filled in by the `state` command (the pipe knows it).
            clients: 0,
        }
    }
}

/// Aspect fit of the game picture into a cw x ch client: (pixels per game pixel, x offset,
/// y offset).
pub fn fit(m: GameMap, cw: i32, ch: i32) -> (f64, f64, f64) {
    let k = (cw as f64 / m.w as f64).min(ch as f64 / m.h as f64);
    (k, (cw as f64 - m.w as f64 * k) / 2.0, (ch as f64 - m.h as f64 * k) / 2.0)
}

static STATE: Mutex<State> = Mutex::new(State::new());
static BOT: AtomicBool = AtomicBool::new(false);
static AGENT: AtomicBool = AtomicBool::new(false);
static FORCE_BG: AtomicBool = AtomicBool::new(true);
static HWND: AtomicUsize = AtomicUsize::new(0);

/// Locks the state (recovers from poisoning: a panic elsewhere must not disable the hook).
pub fn lock() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Lock-free: is the game currently fed virtual input?
pub fn bot_active() -> bool {
    BOT.load(Ordering::Acquire)
}

/// Lock-free: does the agent own the app (mode only, see `State::agent_mode`)?
pub fn agent_mode_active() -> bool {
    AGENT.load(Ordering::Acquire)
}

/// Lock-free: should DirectInput cooperative levels be forced to background/non-exclusive?
pub fn force_background() -> bool {
    FORCE_BG.load(Ordering::Acquire)
}

/// Lock-free: the game window (0 until found).
pub fn hwnd() -> usize {
    HWND.load(Ordering::Acquire)
}

/// The game window if in effective bot mode, else 0.
pub fn bot_hwnd() -> usize {
    if bot_active() { hwnd() } else { 0 }
}

/// Runs `f` under the lock, republishes the lock-free flags and handles human->bot transitions
/// (after unlocking).
pub fn update<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let (r, was, now, mode, new_window) = {
        let mut s = lock();
        let was = s.is_bot();
        let old_hwnd = s.hwnd;
        let r = f(&mut s);
        let now = s.is_bot();
        BOT.store(now, Ordering::Release);
        AGENT.store(s.agent_mode(), Ordering::Release);
        FORCE_BG.store(!s.detached && s.mode != Mode::Human, Ordering::Release);
        HWND.store(s.hwnd, Ordering::Release);
        (r, was, now, s.mode, s.hwnd != 0 && s.hwnd != old_hwnd)
    };
    if was != now {
        log::info!(
            "input owner: {} (mode {mode})",
            if now { "bot" } else { "human" }
        );
    }
    // Entering bot, or (in bot) a new game window: sync the virtual cursor with it.
    if now && (!was || new_window) {
        crate::cursor::on_enter_bot();
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_keys_and_buttons() {
        let key = |n: &str| Key::by_name(n).unwrap();
        let mut s = State::new();
        assert_eq!(s.held(), (vec![], vec![]));
        s.set_key(key("a"), true);
        s.set_key(key("rshift"), true);
        s.set_key(Key { vk: 0xE9, dik: 0 }, true); // a key known by VK only
        s.set_button(Button::Right, true);
        let (keys, buttons) = s.held();
        assert_eq!(buttons, vec![Button::Right]);
        // DIK keys once each; the generic Shift VK and the button VK are not keys.
        assert_eq!(keys.len(), 3, "{keys:?}");
        assert!(keys.iter().any(|k| k.dik == key("a").dik));
        assert!(keys.iter().any(|k| k.dik == key("rshift").dik));
        assert!(keys.contains(&Key { vk: 0xE9, dik: 0 }));
        // Releasing what `held` lists leaves nothing down.
        for k in keys {
            s.set_key(k, false);
        }
        for b in buttons {
            s.set_button(b, false);
        }
        assert_eq!(s.held(), (vec![], vec![]));
        assert!(!s.key_down(0x10) && !s.key_down(0xA1) && !s.key_down(0x41));
    }

    #[test]
    fn forget_held_clears_the_virtual_state() {
        let key = |n: &str| Key::by_name(n).unwrap();
        let mut s = State::new();
        assert!(!s.holds_any());
        assert_eq!(s.forget_held(), (0, 0));
        s.set_key(key("w"), true);
        s.set_key(key("lctrl"), true);
        s.set_button(Button::Left, true);
        assert!(s.holds_any());
        assert_eq!(s.forget_held(), (2, 1));
        assert!(!s.holds_any());
        assert_eq!(s.buttons, 0);
        assert!(!s.key_down(0x11) && !s.key_down(0xA2) && !s.key_down(0x57));
    }
}
