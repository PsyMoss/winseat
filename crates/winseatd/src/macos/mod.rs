//! macOS backend (`backend: "cgevent"`): attach to a running app (or `launch` one in the
//! background) and post input to that process only. Same tools, replies and error codes as on
//! Windows; differences:
//!
//! * input = CGEvents posted with `CGEventPostToPid`: the real cursor never moves, the frontmost
//!   app stays the user's; mouse events carry the window's global point (window origin + x,y);
//! * the "client area" is the whole window (title bar included), in points;
//! * screenshot = ScreenCaptureKit of the window (macOS 14+; background windows too; no shadow,
//!   no cursor, no focus), scaled from Retina pixels down to points so screenshot pixels = input
//!   coordinates;
//! * a pid is trusted only together with the process start time and executable recorded at
//!   attach: if they change (the app exited, the pid was reused) every tool answers `not_found`;
//! * owner is always `agent` (`set_owner human|auto` → `unsupported`): without hooks we cannot see
//!   the user's own clicks in the app; `focus_faked` is false;
//! * needs the Accessibility (input) and Screen Recording (screenshot, window titles) permissions
//!   of the app winseatd runs under; without them those tools fail with code `permission`
//!   (run winseatd through Winseat.app, see packaging/macos).

mod keycode;
mod running;
mod sck;
mod sys;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use winseat_proto::{Button, Key};

use crate::backend::{AppOps, Ownership};
use crate::capture::{self, RgbImage};
use crate::error::{Code, coded, coded_with};
use crate::owned::LaunchRecord;
use crate::registry::{Args, Core, Output, lock, typed_counts};
use crate::{deny, keys, winutil};

use sys::{CGPoint, Event, Identity, Window};

const BACKEND: &str = "cgevent";
/// Pause between the key events of `type_text` (down → up → next character).
const KEY_GAP: Duration = Duration::from_millis(8);
/// Two presses of one button closer than this (and within 4 points) make a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(500);
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(15);
const LAUNCH_POLL: Duration = Duration::from_millis(200);
const MAX_ARGS: usize = 1024;
/// `detach {close: true}`: how long the app gets to quit after `terminate`, and to go away
/// after `forceTerminate`.
const CLOSE_GRACE: Duration = Duration::from_secs(3);
const FORCE_GRACE: Duration = Duration::from_secs(1);
const CLOSE_POLL: Duration = Duration::from_millis(100);

const GRANT_HINT: &str = "install Winseat.app and winseatd (packaging/macos/build.sh), open Winseat once to grant \
    Accessibility and Screen Recording, then start winseatd through it: \
    open -a Winseat --args serve --port 0 --ready-file <file>";

/// macOS settings: one `launch` at a time (the new process is found by a pid diff).
pub struct Config {
    launching: Mutex<()>,
}

impl Config {
    /// `--dll` has no meaning on macOS.
    pub fn new(_dll: Option<PathBuf>) -> Config {
        Config { launching: Mutex::new(()) }
    }

    /// `--helper` has no meaning on macOS.
    pub fn set_helper(&mut self, _helper: Option<PathBuf>) {}
}

fn need_accessibility() -> Result<()> {
    if sys::accessibility() {
        return Ok(());
    }
    Err(coded(
        Code::Permission,
        format!("macOS Accessibility permission is missing (needed to send input); {GRANT_HINT}"),
    ))
}

fn need_screen_recording() -> Result<()> {
    if sys::screen_recording() {
        return Ok(());
    }
    Err(coded(
        Code::Permission,
        format!("macOS Screen Recording permission is missing (needed for screenshots); {GRANT_HINT}"),
    ))
}

fn permissions_json() -> Value {
    json!({ "accessibility": sys::accessibility(), "screen_recording": sys::screen_recording() })
}

/// Startup check: warn (stderr) about missing permissions.
pub fn check_permissions() {
    if !sys::accessibility() {
        eprintln!("winseatd: WARNING: no Accessibility permission: input tools will fail with code 'permission'; {GRANT_HINT}");
    }
    if !sys::screen_recording() {
        eprintln!(
            "winseatd: WARNING: no Screen Recording permission: screenshot/wait_idle will fail with code 'permission' and window titles are hidden; {GRANT_HINT}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Apps

/// What we sent and still hold, per app.
#[derive(Default)]
struct Input {
    /// Window the events go to (0 = pick again).
    window: u32,
    /// Last pointer position in window points (None until the first move).
    cursor: Option<(i32, i32)>,
    /// Held buttons (bit per Button).
    buttons: u8,
    /// Held modifier keys (kVK code → flag) and other held keys (kVK codes).
    mods: BTreeMap<u16, u64>,
    keys: BTreeSet<u16>,
    /// Last press: when, button, where, click count (for double clicks).
    last_press: Option<(Instant, Button, (i32, i32), i64)>,
}

impl Input {
    fn flags(&self) -> u64 {
        self.mods.values().fold(0, |a, f| a | f)
    }
}

pub struct App {
    pub id: String,
    pub pid: u32,
    /// Start time + executable recorded at attach; a different one means another process.
    ident: Identity,
    /// Set once the identity check failed: the app is gone for good.
    dead: AtomicBool,
    input: Mutex<Input>,
    /// Set when winseatd started the app with `launch`: `detach {close: true}` may end it.
    launch: Mutex<Option<LaunchRecord>>,
}

/// Process start time in µs since 1970 (the creation time `owned` compares).
fn start_us(ident: &Identity) -> u64 {
    ident.start.0.saturating_mul(1_000_000).saturating_add(ident.start.1)
}

/// Global point of a point inside `w`.
fn at(w: &Window, (x, y): (i32, i32)) -> CGPoint {
    CGPoint { x: w.x + x as f64, y: w.y + y as f64 }
}

fn center(w: &Window) -> (i32, i32) {
    ((w.width / 2.0) as i32, (w.height / 2.0) as i32)
}

/// The app's window: visible ones first, then the largest.
fn pick_window(pid: u32) -> Option<Window> {
    sys::windows().into_iter().filter(|w| w.pid == pid).max_by_key(|w| (w.visible(), w.area()))
}

/// (down, up, dragged) event types and the CG button number.
fn button_events(b: Button) -> (u32, u32, u32, u32) {
    match b {
        Button::Left => (sys::EV_LEFT_DOWN, sys::EV_LEFT_UP, sys::EV_LEFT_DRAGGED, 0),
        Button::Right => (sys::EV_RIGHT_DOWN, sys::EV_RIGHT_UP, sys::EV_RIGHT_DRAGGED, 1),
        Button::Middle => (sys::EV_OTHER_DOWN, sys::EV_OTHER_UP, sys::EV_OTHER_DRAGGED, 2),
    }
}

const BUTTONS: [Button; 3] = [Button::Left, Button::Right, Button::Middle];

impl App {
    /// Records the process identity (call before the deny check; `window` verifies it after).
    fn new(pid: u32) -> Result<App> {
        let ident = sys::identity(pid)
            .ok_or_else(|| coded(Code::NotFound, format!("cannot query process {pid} (does it exist?)")))?;
        Ok(App {
            id: format!("app-{pid}"),
            pid,
            ident,
            dead: AtomicBool::new(false),
            input: Mutex::new(Input::default()),
            launch: Mutex::new(None),
        })
    }

    /// Is the pid still the launched process: same identity as at attach (start time and
    /// executable) and, per the launch record, started by our `launch`?
    fn still_launched(&self, rec: &LaunchRecord) -> bool {
        let now = sys::identity(self.pid);
        now.as_ref() == Some(&self.ident) && rec.is_ours(self.pid, now.as_ref().map(start_us))
    }

    /// Poll until the launched process is gone (true) or `grace` has passed (false).
    fn wait_gone(&self, rec: &LaunchRecord, grace: Duration) -> bool {
        let deadline = Instant::now() + grace;
        loop {
            if !self.still_launched(rec) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(CLOSE_POLL);
        }
    }

    /// Signal the process, right after checking it is still the launched one (fallback for a
    /// process without an NSRunningApplication).
    fn signal(&self, rec: &LaunchRecord, sig: libc::c_int) -> bool {
        let Ok(p) = libc::pid_t::try_from(self.pid) else {
            return false;
        };
        // SAFETY: plain kill(2) on a pid just verified to be our launched process.
        p > 0 && self.still_launched(rec) && unsafe { libc::kill(p, sig) } == 0
    }

    /// Is the pid still the process we attached to (same start time and executable)? Once it is
    /// not, the app stays dead: code `not_found`.
    fn verify(&self) -> Result<()> {
        if !self.dead.load(Ordering::Relaxed) && sys::identity(self.pid).as_ref() == Some(&self.ident) {
            return Ok(());
        }
        if !self.dead.swap(true, Ordering::Relaxed) {
            eprintln!("winseatd: {} exited (pid {} is gone or belongs to another process now)", self.id, self.pid);
        }
        Err(coded(
            Code::NotFound,
            format!("the app exited ({}: process {} is gone or the pid now belongs to another program); attach or launch again", self.id, self.pid),
        ))
    }

    /// The window events go to: the cached one while it is visible, else picked again (after
    /// the identity and deny-list checks pass again).
    fn window(&self) -> Result<Window> {
        self.verify()?;
        let cached = lock(&self.input).window;
        if cached != 0 {
            if let Some(w) = sys::window(cached).filter(|w| w.pid == self.pid && w.visible()) {
                return Ok(w);
            }
        }
        deny::check(self.pid)?;
        let w = pick_window(self.pid)
            .ok_or_else(|| coded(Code::NoWindow, format!("process {} has no window", self.pid)))?;
        lock(&self.input).window = w.id;
        Ok(w)
    }

    /// Post one event to the app, if it is still the same process.
    fn post(&self, e: &Event) -> Result<()> {
        self.verify()?;
        e.post(self.pid)
    }

    fn post_mouse(&self, kind: u32, button: u32, w: &Window, pos: (i32, i32), flags: u64, clicks: Option<i64>) -> Result<()> {
        let e = Event::mouse(kind, at(w, pos), button)?;
        e.set_flags(flags);
        if let Some(n) = clicks {
            e.set_int(sys::FIELD_CLICK_STATE, n);
        }
        // Route the event to this window even while it is in the background.
        e.set_int(sys::FIELD_WINDOW_UNDER_POINTER, w.id as i64);
        e.set_int(sys::FIELD_WINDOW_THAT_CAN_HANDLE, w.id as i64);
        self.post(&e)
    }

    /// One key event. `flags_changed`: a modifier key (sent as the window server does).
    fn post_key(&self, code: u16, down: bool, flags: u64, text: Option<&[u16]>, flags_changed: bool) -> Result<()> {
        let e = Event::keyboard(code, down)?;
        if flags_changed {
            e.set_type(sys::EV_FLAGS_CHANGED);
        }
        e.set_flags(flags);
        if let Some(t) = text {
            e.set_unicode(t);
        }
        self.post(&e)
    }

    /// Release every key and button we still hold (detach/exit). Best effort.
    fn release_all(&self) {
        let (keys, mods, buttons) = {
            let s = lock(&self.input);
            (s.keys.iter().copied().collect::<Vec<_>>(), s.mods.keys().copied().collect::<Vec<_>>(), s.buttons)
        };
        if !sys::accessibility() {
            return;
        }
        for b in BUTTONS {
            if buttons & b.bit() != 0 {
                let _ = self.button(b, false);
            }
        }
        for code in keys {
            let _ = self.post_key(code, false, 0, None, false);
        }
        for code in mods.into_iter().rev() {
            let _ = self.post_key(code, false, 0, None, true);
        }
        let mut s = lock(&self.input);
        s.keys.clear();
        s.mods.clear();
        s.buttons = 0;
    }
}

impl AppOps for App {
    fn id(&self) -> &str {
        &self.id
    }

    fn pid(&self) -> u32 {
        self.pid
    }

    fn backend(&self) -> &'static str {
        BACKEND
    }

    /// Always the agent's: we cannot see the user's own clicks inside the app.
    fn ownership(&self) -> Result<Ownership> {
        Ok(Ownership { owner: "agent", mode: BACKEND, human: false })
    }

    fn size(&self) -> Result<(i32, i32)> {
        let w = self.window()?;
        Ok((w.width.round() as i32, w.height.round() as i32))
    }

    fn capture(&self) -> Result<RgbImage> {
        need_screen_recording()?;
        let w = self.window()?;
        let (img, w) = sck::capture(&w, &|| {
            self.verify()?;
            deny::check(self.pid)
        })?;
        // Usually the same window; if ScreenCaptureKit had to pick another, input follows it.
        lock(&self.input).window = w.id;
        // Retina: the picture has 2x (or other) pixels per point; input uses points.
        let (pw, ph) = (w.width.round().max(1.0) as u32, w.height.round().max(1.0) as u32);
        if img.width > pw || img.height > ph {
            return Ok(capture::downscale(img, pw.max(ph)).0);
        }
        Ok(img)
    }

    fn move_to(&self, x: i32, y: i32) -> Result<()> {
        need_accessibility()?;
        let w = self.window()?;
        let mut s = lock(&self.input);
        // While a button is held a move is a drag of that button (as the window server sends it).
        let (kind, button) = match BUTTONS.iter().find(|b| s.buttons & b.bit() != 0) {
            Some(b) => {
                let (_, _, drag, n) = button_events(*b);
                (drag, n)
            }
            None => (sys::EV_MOVED, 0),
        };
        self.post_mouse(kind, button, &w, (x, y), s.flags(), None)?;
        s.cursor = Some((x, y));
        Ok(())
    }

    fn button(&self, button: Button, down: bool) -> Result<()> {
        need_accessibility()?;
        let w = self.window()?;
        let mut s = lock(&self.input);
        let pos = *s.cursor.get_or_insert_with(|| center(&w));
        let (down_ev, up_ev, _, n) = button_events(button);
        let clicks = if down {
            let now = Instant::now();
            let count = match s.last_press {
                Some((t, b, p, c))
                    if b == button
                        && now.duration_since(t) < DOUBLE_CLICK
                        && (p.0 - pos.0).abs() <= 4
                        && (p.1 - pos.1).abs() <= 4 =>
                {
                    c + 1
                }
                _ => 1,
            };
            s.last_press = Some((now, button, pos, count));
            count
        } else {
            s.last_press.filter(|(_, b, _, _)| *b == button).map_or(1, |(_, _, _, c)| c)
        };
        self.post_mouse(if down { down_ev } else { up_ev }, n, &w, pos, s.flags(), Some(clicks))?;
        if down {
            s.buttons |= button.bit();
        } else {
            s.buttons &= !button.bit();
        }
        Ok(())
    }

    fn click(&self, button: Button, hold_ms: u32) -> Result<()> {
        self.button(button, true)?;
        std::thread::sleep(Duration::from_millis(hold_ms as u64));
        self.button(button, false)
    }

    fn wheel(&self, amount: i64, horizontal: bool) -> Result<()> {
        need_accessibility()?;
        let w = self.window()?;
        let notches = i32::try_from(amount).map_err(|_| anyhow!("amount {amount} is out of range"))?;
        // Ours: positive = up (vertical) / right (horizontal). CoreGraphics: up / left.
        let e = if horizontal { Event::scroll(0, -notches)? } else { Event::scroll(notches, 0)? };
        let mut s = lock(&self.input);
        let pos = *s.cursor.get_or_insert_with(|| center(&w));
        e.set_location(at(&w, pos));
        e.set_flags(s.flags());
        self.post(&e)
    }

    fn key_down(&self, key: Key) -> Result<()> {
        need_accessibility()?;
        let code = keycode::keycode(key)?;
        let mut s = lock(&self.input);
        match keycode::modifier_flag(key) {
            Some(flag) => {
                s.mods.insert(code, flag);
                self.post_key(code, true, s.flags(), None, true)
            }
            None => {
                s.keys.insert(code);
                self.post_key(code, true, s.flags(), None, false)
            }
        }
    }

    fn key_up(&self, key: Key) -> Result<()> {
        need_accessibility()?;
        let code = keycode::keycode(key)?;
        let mut s = lock(&self.input);
        match keycode::modifier_flag(key) {
            Some(_) => {
                s.mods.remove(&code);
                self.post_key(code, false, s.flags(), None, true)
            }
            None => {
                s.keys.remove(&code);
                self.post_key(code, false, s.flags(), None, false)
            }
        }
    }

    fn tap(&self, key: Key, hold_ms: u32) -> Result<()> {
        self.key_down(key)?;
        std::thread::sleep(Duration::from_millis(hold_ms as u64));
        self.key_up(key)
    }

    fn combo(&self, keys: &[Key], hold_ms: u32) -> Result<()> {
        let (last, mods) = keys.split_last().ok_or_else(|| anyhow!("empty key combo"))?;
        let mut down = Vec::new();
        let r = (|| -> Result<()> {
            for m in mods {
                self.key_down(*m)?;
                down.push(*m);
            }
            self.tap(*last, hold_ms)
        })();
        let mut release_err = None;
        for m in down.iter().rev() {
            if let Err(e) = self.key_up(*m) {
                if release_err.is_none() {
                    release_err = Some(e);
                }
            }
        }
        r?;
        release_err.map_or(Ok(()), Err)
    }

    /// Every character goes as a key down/up pair, 8 ms apart, with the character itself as the
    /// event's text (so the keyboard layout does not matter: Hebrew, Russian, emoji work).
    /// Characters a US layout types (ASCII) also carry their real key code and Shift, for apps
    /// that read key codes; others use key code 0. Enter and Tab are plain key presses.
    /// `hold_ms` does not apply; `delay` is an extra pause between characters.
    fn type_text(&self, text: &str, _hold_ms: u32, delay: Duration) -> Result<Value> {
        need_accessibility()?;
        let items = keys::text_to_items(text)?;
        // text_to_items yields one item per character except '\r' (and fails on U+0000).
        let chars = text.chars().filter(|c| *c != '\r');
        for (i, (c, item)) in chars.zip(&items).enumerate() {
            if i > 0 && !delay.is_zero() {
                std::thread::sleep(delay);
            }
            let held = lock(&self.input).flags();
            let (code, flags) = match item {
                keys::TextItem::Stroke(s) => {
                    (keycode::keycode(s.key)?, if s.shift { held | keycode::FLAG_SHIFT } else { held })
                }
                keys::TextItem::Char(_) => (0, held),
            };
            let mut buf = [0u16; 2];
            let units: &[u16] = c.encode_utf16(&mut buf);
            let text = if code == keycode::RETURN || code == keycode::TAB { None } else { Some(units) };
            self.post_key(code, true, flags, text, false)?;
            std::thread::sleep(KEY_GAP);
            self.post_key(code, false, flags, text, false)?;
            std::thread::sleep(KEY_GAP);
        }
        Ok(typed_counts(&items))
    }

    fn set_owner(&self, owner: &str) -> Result<Value> {
        match owner {
            "agent" => Ok(json!({ "owner": "agent", "mode": BACKEND })),
            "human" | "auto" => Err(coded(
                Code::Unsupported,
                "on macOS the agent always owns the app: winseatd cannot see your own clicks in it (detach to stop the agent)",
            )),
            o => bail!("bad owner {o:?} (agent, human, auto)"),
        }
    }

    fn state(&self) -> Result<Value> {
        let w = self.window().ok();
        let s = lock(&self.input);
        let pos = s.cursor;
        Ok(json!({
            "app_id": self.id,
            "pid": self.pid,
            "backend": BACKEND,
            "mode": BACKEND,
            "owner": "agent",
            "cursor": pos.map(|(x, y)| json!({ "x": x, "y": y })),
            "buttons": {
                "left": s.buttons & Button::Left.bit() != 0,
                "right": s.buttons & Button::Right.bit() != 0,
                "middle": s.buttons & Button::Middle.bit() != 0,
            },
            "focus_faked": false,
            "alive": winutil::pid_alive(self.pid) && w.is_some(),
            "hwnd": null,
            "window_id": w.as_ref().map(|w| w.id),
            "title": w.as_ref().map(|w| w.title.clone()),
            "size": w.as_ref().map(|w| json!({ "width": w.width.round() as i64, "height": w.height.round() as i64 })),
            "on_screen": w.as_ref().map(|w| w.visible()),
            "permissions": permissions_json(),
        }))
    }

    fn close(&self) -> Value {
        self.release_all();
        json!({ "note": "the app keeps running; held keys and buttons were released" })
    }

    fn launched(&self) -> bool {
        lock(&self.launch).is_some()
    }

    /// NSRunningApplication `terminate`, up to 3 s, then `forceTerminate` (SIGTERM / SIGKILL
    /// when the process has no NSRunningApplication). Only the launched pid, and only while its
    /// start time is still the recorded one.
    fn terminate(&self) -> Value {
        let Some(rec) = lock(&self.launch).clone() else {
            return json!({ "closed": false, "killed": 0 });
        };
        if !self.still_launched(&rec) {
            return json!({ "closed": true, "killed": 0 });
        }
        if !running::quit(self.pid, false) {
            self.signal(&rec, libc::SIGTERM);
        }
        if self.wait_gone(&rec, CLOSE_GRACE) {
            eprintln!("winseatd: close {}: quit", self.id);
            return json!({ "closed": true, "killed": 0 });
        }
        if !(self.still_launched(&rec) && running::quit(self.pid, true)) {
            self.signal(&rec, libc::SIGKILL);
        }
        let gone = self.wait_gone(&rec, FORCE_GRACE);
        eprintln!("winseatd: close {}: force-terminated, gone={gone}", self.id);
        json!({ "closed": gone, "killed": u32::from(gone) })
    }
}

// ---------------------------------------------------------------------------------------------
// Platform tools

/// Does a process match `q`: its app name (window owner), bundle name (`TextEdit`,
/// `TextEdit.app`), executable name, or a full path of the bundle or the executable?
/// Case-insensitive.
fn app_matches(q: &str, exe_path: Option<&str>, owner: &str) -> bool {
    let q = q.trim().trim_end_matches('/');
    if q.is_empty() {
        return false;
    }
    let ql = q.to_lowercase();
    let qname = ql.strip_suffix(".app").unwrap_or(&ql);
    if !owner.is_empty() && owner.to_lowercase() == qname {
        return true;
    }
    let Some(path) = exe_path else {
        return false;
    };
    if winutil::exe_matches(q, path) {
        return true;
    }
    match deny::bundle_path(path) {
        Some(b) if q.contains('/') => b.to_lowercase() == ql,
        Some(b) => {
            let name = winutil::file_name(b).to_lowercase();
            name.strip_suffix(".app").unwrap_or(&name) == qname
        }
        None => false,
    }
}

fn join(pids: &[u32]) -> String {
    pids.iter().map(u32::to_string).collect::<Vec<_>>().join(", ")
}

fn to_pid(v: u64) -> Result<u32> {
    u32::try_from(v).ok().filter(|p| *p != 0).ok_or_else(|| anyhow!("bad pid {v}"))
}

/// The one pid among `pids` (sorted, unique), or not_found / bad_request naming them.
fn one_pid(pids: BTreeSet<u32>, what: &str, none_hint: &str) -> Result<u32> {
    let pids: Vec<u32> = pids.into_iter().collect();
    match pids.as_slice() {
        [] => Err(coded(Code::NotFound, format!("no process with a window {what}{none_hint}"))),
        [pid] => Ok(*pid),
        many => Err(coded(
            Code::BadRequest,
            format!("{} processes have a window {what} (pids {}); attach by pid", many.len(), join(many)),
        )),
    }
}

/// Exe paths of window owners, looked up once per pid.
#[derive(Default)]
struct ExeCache(BTreeMap<u32, Option<String>>);

impl ExeCache {
    fn get(&mut self, pid: u32) -> Option<String> {
        self.0.entry(pid).or_insert_with(|| winutil::process_exe(pid)).clone()
    }
}

/// Validated `launch` arguments: argv and extra environment.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LaunchSpec {
    argv: Vec<String>,
    env: Vec<(String, String)>,
}

/// Is `k` a valid environment variable name ([A-Za-z_][A-Za-z0-9_]*)?
/// Variables that make a program load foreign code; refused in `launch` env. Best effort, not a
/// sandbox: whoever holds the token can start programs anyway.
fn loader_var(k: &str) -> bool {
    const PREFIXES: [&str; 3] = ["DYLD_", "LD_", "MallocStackLogging"];
    const NAMES: [&str; 18] = [
        "PYTHONPATH", "PYTHONHOME", "PYTHONSTARTUP", "PYTHONINSPECT", "NODE_OPTIONS", "NODE_PATH",
        "PERL5LIB", "PERL5OPT", "PERLLIB", "RUBYOPT", "RUBYLIB", "ELECTRON_RUN_AS_NODE",
        "JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS", "JDK_JAVA_OPTIONS", "BASH_ENV", "ENV", "CFNETWORK_LIBRARY_PATH",
    ];
    PREFIXES.iter().any(|p| k.starts_with(p)) || NAMES.contains(&k)
}

fn env_name_ok(k: &str) -> bool {
    let mut b = k.bytes();
    b.next().is_some_and(|c| c.is_ascii_alphabetic() || c == b'_') && b.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// `command` = non-empty argv array of strings (argv[0] = app name, bundle path or bundle id-less
/// path); `env` = object of strings with plain names.
fn parse_launch(command: Option<&Value>, env: Option<&Value>) -> Result<LaunchSpec> {
    let arr = match command {
        None => bail!("missing command (an argv array, e.g. [\"TextEdit\"] or [\"/Applications/Safari.app\", \"https://example.com\"])"),
        Some(Value::Array(a)) => a,
        Some(_) => bail!("command must be an array of strings (argv: the app, then its arguments); no shell is used"),
    };
    if arr.is_empty() {
        bail!("command must not be empty");
    }
    if arr.len() > MAX_ARGS {
        bail!("command has {} arguments (max {MAX_ARGS})", arr.len());
    }
    let mut argv = Vec::with_capacity(arr.len());
    for (i, v) in arr.iter().enumerate() {
        let s = v.as_str().ok_or_else(|| anyhow!("command[{i}] must be a string"))?;
        if s.contains('\0') {
            bail!("command[{i}] contains U+0000");
        }
        argv.push(s.to_string());
    }
    if argv[0].trim().is_empty() {
        bail!("command[0] (the app) must not be empty");
    }
    let mut vars = Vec::new();
    match env {
        None => {}
        Some(Value::Object(m)) => {
            for (k, v) in m {
                if !env_name_ok(k) {
                    bail!("env: bad variable name {k:?}");
                }
                if loader_var(k) {
                    bail!("env: {k} is not allowed (it could load foreign code into the app)");
                }
                let v = v.as_str().ok_or_else(|| anyhow!("env.{k} must be a string"))?;
                if v.contains('\0') {
                    bail!("env.{k} contains U+0000");
                }
                vars.push((k.clone(), v.to_string()));
            }
        }
        Some(_) => bail!("env must be an object of strings"),
    }
    Ok(LaunchSpec { argv, env: vars })
}

/// `open` arguments for a launch: new instance (`-n`), not brought to the front (`-g`), the app
/// by name or path (`-a`), extra environment (`--env`), its arguments after `--args`.
fn open_args(spec: &LaunchSpec) -> Vec<String> {
    let mut v: Vec<String> = vec!["-g".into(), "-n".into(), "-a".into(), spec.argv[0].clone()];
    for (k, val) in &spec.env {
        v.push("--env".into());
        v.push(format!("{k}={val}"));
    }
    if spec.argv.len() > 1 {
        v.push("--args".into());
        v.extend(spec.argv[1..].iter().cloned());
    }
    v
}

impl Core {
    /// Every app's normal windows (layer 0), front to back, winseatd's own excluded.
    pub(crate) fn list_windows(&self, a: &Args) -> Result<Output> {
        let filter = a.str("filter")?.map(|f| f.to_lowercase());
        let exe_filter = a.str("exe")?;
        let attached: BTreeSet<u32> = lock(&self.apps).values().map(|app| app.pid).collect();
        let me = std::process::id();
        let mut exes = ExeCache::default();
        let mut out = Vec::new();
        for w in sys::windows() {
            if w.pid == me {
                continue;
            }
            let exe_path = exes.get(w.pid);
            let exe = exe_path.as_deref().map(winutil::file_name).unwrap_or("").to_string();
            if let Some(f) = &filter {
                let hit = [&w.title, &exe, &w.owner].iter().any(|s| s.to_lowercase().contains(f.as_str()));
                if !hit {
                    continue;
                }
            }
            if let Some(q) = exe_filter {
                if !app_matches(q, exe_path.as_deref(), &w.owner) {
                    continue;
                }
            }
            out.push(json!({
                "hwnd": null,
                "window_id": w.id,
                "pid": w.pid,
                "title": w.title,
                "app_name": w.owner,
                "exe": exe,
                "exe_path": exe_path,
                "bits": 64,
                "size": { "width": w.width.round() as i64, "height": w.height.round() as i64 },
                "position": { "x": w.x.round() as i64, "y": w.y.round() as i64 },
                "on_screen": w.visible(),
                "app_id": attached.contains(&w.pid).then(|| format!("app-{}", w.pid)),
            }));
        }
        Ok(Output::of(json!({ "windows": out })))
    }

    /// `attach {pid | title | exe}`: any process of this user with a window.
    pub(crate) fn attach(&self, a: &Args) -> Result<Output> {
        match a.str("backend")? {
            None | Some(BACKEND) => {}
            Some(b @ ("hook" | "sandbox")) => {
                return Err(coded(Code::Unsupported, format!("backend {b:?} is not available on macOS (use {BACKEND:?})")));
            }
            Some(b) => bail!("unknown backend {b:?}"),
        }
        if a.get("cmdline_contains").is_some() || a.get("child_of").is_some() {
            return Err(coded(Code::Unsupported, "cmdline_contains and child_of are Windows-only; on macOS attach by pid, title or exe"));
        }
        let pid = match (a.u64("pid")?, a.str("title")?, a.str("exe")?) {
            (Some(pid), _, _) => to_pid(pid)?,
            (None, Some(title), _) => pid_by_title(title)?,
            (None, None, Some(exe)) => pid_by_exe(exe)?,
            (None, None, None) => bail!("give pid, title or exe"),
        };
        self.attach_pid(pid)
    }

    /// Identity, deny-list, find the window, register. Shared by `attach` and `launch`.
    fn attach_pid(&self, pid: u32) -> Result<Output> {
        let id = format!("app-{pid}");
        let existing = lock(&self.apps).get(&id).cloned();
        if let Some(app) = existing {
            if app.verify().is_ok() {
                deny::check(pid)?;
                return attach_reply(&app, true);
            }
            // The pid belongs to a new process now: the old entry goes, the new one is checked
            // from scratch below.
            let mut apps = lock(&self.apps);
            if apps.get(&id).is_some_and(|a| Arc::ptr_eq(a, &app)) {
                apps.remove(&id);
            }
        }
        // Identity first, then the deny check; `window` verifies the identity again, so a pid
        // reused in between is caught. Another user's process cannot be queried: the deny
        // check then gives the clearer answer (`denied`).
        let app = match App::new(pid) {
            Ok(app) => Arc::new(app),
            Err(e) => {
                deny::check(pid)?;
                return Err(e);
            }
        };
        deny::check(pid)?;
        app.window()?;
        let app = lock(&self.apps).entry(id).or_insert(app).clone();
        attach_reply(&app, false)
    }

    /// `launch {command, env?}`: `open -g -n -a <app> [--env K=V]… --args …` (LaunchServices,
    /// not activated: the frontmost app stays the user's), then attach to the new process once it
    /// shows a window (up to 15 s).
    pub(crate) fn launch(&self, a: &Args) -> Result<Output> {
        for k in ["width", "height", "cwd", "find"] {
            if a.get(k).is_some() {
                bail!("{k} is not a launch argument on macOS (command, env)");
            }
        }
        let spec = parse_launch(a.get("command"), a.get("env"))?;
        deny::check_launch(&spec.argv[0])?;
        let target = spec.argv[0].clone();
        let _one_at_a_time = lock(&self.cfg.launching);
        // Pids alive before `open` cannot be the new instance.
        let before: BTreeSet<u32> = sys::all_pids().into_iter().collect();
        let out = Command::new("/usr/bin/open")
            .args(open_args(&spec))
            .stdin(Stdio::null())
            .output()
            .map_err(|e| coded(Code::Internal, format!("cannot run open: {e}")))?;
        if !out.status.success() {
            let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let code = if why.contains("Unable to find") || why.contains("does not exist") { Code::NotFound } else { Code::Internal };
            return Err(coded(code, format!("open -a {target:?} failed ({}): {why}", out.status)));
        }
        eprintln!("winseatd: launch command={}", winutil::isolate(&spec.argv.join(" ")));
        let me = std::process::id();
        let deadline = Instant::now() + LAUNCH_TIMEOUT;
        let mut exes = ExeCache::default();
        let pid = loop {
            let found = sys::windows()
                .into_iter()
                .filter(|w| w.pid != me && !before.contains(&w.pid))
                .filter(|w| app_matches(&target, exes.get(w.pid).as_deref(), &w.owner))
                .max_by_key(|w| (w.visible(), w.area()));
            if let Some(w) = found {
                break w.pid;
            }
            if Instant::now() >= deadline {
                return Err(coded_with(
                    Code::Timeout,
                    format!("{target:?} was started, but no new window of it appeared within {} s", LAUNCH_TIMEOUT.as_secs()),
                    json!({ "command": spec.argv }),
                ));
            }
            std::thread::sleep(LAUNCH_POLL);
        };
        let mut out = self.attach_pid(pid)?;
        out.data.insert("launched_pid".into(), json!(pid));
        // `detach {close: true}` may end this process later (checked against its start time).
        if let Some(app) = lock(&self.apps).get(&format!("app-{pid}")) {
            *lock(&app.launch) = Some(LaunchRecord::new(pid, Some(start_us(&app.ident)), before));
        }
        Ok(out)
    }

    /// `view` exists only for Linux seats; macOS apps are on the desktop.
    pub(crate) fn view(&self, _a: &Args) -> Result<Output> {
        Err(coded(Code::Unsupported, "view is only for Linux seats; on macOS the app window is on your desktop"))
    }
}

fn attach_reply(app: &App, already: bool) -> Result<Output> {
    let w = app.window()?;
    let exe = winutil::process_exe(app.pid);
    eprintln!(
        "winseatd: attach {} exe={} title={} backend={BACKEND}{}",
        app.id,
        winutil::isolate(exe.as_deref().map(winutil::file_name).unwrap_or("?")),
        winutil::isolate(&w.title),
        if already { " already_attached=true" } else { "" },
    );
    Ok(Output::of(json!({
        "app_id": app.id,
        "pid": app.pid,
        "backend": BACKEND,
        "hwnd": null,
        "window_id": w.id,
        "title": w.title,
        "app_name": w.owner,
        "exe_path": exe,
        "size": { "width": w.width.round() as i64, "height": w.height.round() as i64 },
        "on_screen": w.visible(),
        "already_attached": already,
        "permissions": permissions_json(),
    })))
}

fn pid_by_title(title: &str) -> Result<u32> {
    if title.trim().is_empty() {
        bail!("title must not be empty");
    }
    let t = title.to_lowercase();
    let me = std::process::id();
    let pids = sys::windows().into_iter().filter(|w| w.pid != me && w.title.to_lowercase().contains(&t)).map(|w| w.pid).collect();
    let hint = if sys::screen_recording() { "" } else { " (window titles are hidden without the Screen Recording permission; attach by exe or pid)" };
    one_pid(pids, &format!("whose title contains {title:?}"), hint)
}

fn pid_by_exe(q: &str) -> Result<u32> {
    if q.trim().is_empty() {
        bail!("exe must not be empty");
    }
    let me = std::process::id();
    let mut exes = ExeCache::default();
    let pids = sys::windows()
        .into_iter()
        .filter(|w| w.pid != me && app_matches(q, exes.get(w.pid).as_deref(), &w.owner))
        .map(|w| w.pid)
        .collect();
    one_pid(pids, &format!("running {q:?}"), "")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::code_of;

    #[test]
    fn app_names() {
        let p = Some("/System/Applications/TextEdit.app/Contents/MacOS/TextEdit");
        assert!(app_matches("TextEdit", p, ""));
        assert!(app_matches("textedit.app", p, ""));
        assert!(app_matches("/System/Applications/TextEdit.app", p, ""));
        assert!(app_matches("/System/Applications/TextEdit.app/", p, ""));
        assert!(app_matches("/System/Applications/TextEdit.app/Contents/MacOS/TextEdit", p, ""));
        assert!(!app_matches("/Applications/TextEdit.app", p, ""));
        assert!(!app_matches("Text", p, ""));
        assert!(!app_matches("", p, "TextEdit"));
        // Localized app name (window owner) and an exe named differently from the bundle.
        let code = Some("/Applications/Visual Studio Code.app/Contents/MacOS/Electron");
        assert!(app_matches("Visual Studio Code", code, ""));
        assert!(app_matches("electron", code, ""));
        assert!(app_matches("Code", code, "Code"));
        assert!(app_matches("מחשבון", None, "מחשבון"));
        assert!(!app_matches("Safari", None, "TextEdit"));
    }

    #[test]
    fn launch_args() {
        let s = parse_launch(Some(&json!(["TextEdit"])), None).unwrap();
        assert_eq!(open_args(&s), vec!["-g", "-n", "-a", "TextEdit"]);
        let s = parse_launch(
            Some(&json!(["/Applications/Safari.app", "https://example.com/שלום", "--x"])),
            Some(&json!({"LANG": "he_IL.UTF-8"})),
        )
        .unwrap();
        assert_eq!(
            open_args(&s),
            vec!["-g", "-n", "-a", "/Applications/Safari.app", "--env", "LANG=he_IL.UTF-8", "--args", "https://example.com/שלום", "--x"]
        );
        let bad = |c: Value, e: Option<Value>| parse_launch(Some(&c), e.as_ref()).is_err();
        assert!(parse_launch(None, None).is_err());
        assert!(bad(json!("TextEdit"), None));
        assert!(bad(json!([]), None));
        assert!(bad(json!([" "]), None));
        assert!(bad(json!(["a", 1]), None));
        assert!(bad(json!(["a\u{0}"]), None));
        assert!(bad(json!(["a"]), Some(json!({"A=B": "1"}))));
        assert!(bad(json!(["a"]), Some(json!({"A": 1}))));
        assert!(bad(json!(["a"]), Some(json!(["A"]))));
    }

    #[test]
    fn process_identity() {
        let me = std::process::id();
        let id = sys::identity(me).expect("own identity");
        assert_eq!(sys::identity(me).as_ref(), Some(&id));
        assert!(!id.exe.is_empty());
        assert!(sys::identity(0).is_none());
        assert!(App::new(me).unwrap().verify().is_ok());
        // Same pid, other start time: a reused pid. Dead from then on.
        let mut other = App::new(me).unwrap();
        other.ident.start.1 = other.ident.start.1.wrapping_add(1);
        assert_eq!(code_of(&other.verify().unwrap_err()), Code::NotFound);
        other.ident = id;
        assert_eq!(code_of(&other.verify().unwrap_err()), Code::NotFound);
        assert_eq!(code_of(&other.window().unwrap_err()), Code::NotFound);
    }

    #[test]
    fn mac_tool_codes() {
        let core = Core::new(None);
        let code = |tool: &str, args: Value| code_of(&core.call(tool, &args).unwrap_err());
        assert_eq!(code("attach", json!({"backend": "sandbox", "pid": 4})), Code::Unsupported);
        assert_eq!(code("attach", json!({"backend": "hook", "pid": 4})), Code::Unsupported);
        assert_eq!(code("attach", json!({"backend": "nope", "pid": 4})), Code::BadRequest);
        assert_eq!(code("attach", json!({})), Code::BadRequest);
        assert_eq!(code("attach", json!({"pid": 0})), Code::BadRequest);
        assert_eq!(code("attach", json!({"pid": std::process::id()})), Code::Denied);
        assert_eq!(code("attach", json!({"cmdline_contains": "x"})), Code::Unsupported);
        assert_eq!(code("attach", json!({"exe": "no-such-program-1f3a9c"})), Code::NotFound);
        assert_eq!(code("launch", json!({})), Code::BadRequest);
        assert_eq!(code("launch", json!({"command": ["TextEdit"], "width": 800})), Code::BadRequest);
        assert_eq!(code("launch", json!({"command": ["/System/Applications/System Settings.app"]})), Code::Denied);
        assert_eq!(code("launch", json!({"command": ["sudo", "x"]})), Code::Denied);
        assert_eq!(code("view", json!({"app_id": "app-1"})), Code::Unsupported);
        // Never panics, with or without the Screen Recording permission.
        assert!(core.call("list_windows", &Value::Null).unwrap().data["windows"].is_array());
    }
}
