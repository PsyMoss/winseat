//! Windows backend: attach to a running process, inject `winseat_hook.dll` if needed, and drive
//! it over the hook's named pipe (one persistent connection per app). Input is mapped onto the
//! hook's pipe commands (move/down/up/click/key_down/key_up/tap/char/wheel/mode/state);
//! screenshots use PrintWindow without focusing (`capture.rs`).

pub mod capture;
mod close;
mod launch;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use winseat_core::win;
use winseat_proto::{Button, Command, Key, Mode, Reply, StateInfo};

use crate::backend::{AppOps, Info, Live, Ownership, owner_of_mode, parse_xy, says_delivered};
use crate::capture::RgbImage;
use crate::error::{Code, CodeExt, coded, coded_with};
use crate::owned::LaunchRecord;
use crate::procs::{self, Candidate, Pick};
use crate::registry::{Args, Core, Output, lock, typed_counts, wheel_delta};
use crate::{deny, keys, winutil};

const PIPE_BUSY_WAIT: Duration = Duration::from_secs(5);
/// `launch`: how often to look for the new window.
/// Set in the environment of an app started with `launch {early: true}` (read by the hook).
const EARLY_ENV: &str = "WINSEAT_EARLY";
const LAUNCH_POLL: Duration = Duration::from_millis(200);
/// How long `launch` keeps the foreground locked after attaching.
const LAUNCH_SETTLE: Duration = Duration::from_millis(2000);
/// `launch`: the second check that the app has not taken the foreground, this long after the
/// first (some apps activate late).
const LAUNCH_REFOCUS_AGAIN: Duration = Duration::from_millis(1000);

/// `--dll` and `--helper`.
pub struct Config {
    dll: Option<PathBuf>,
    /// `--helper`: winseat.exe of the other bitness (default: looked up next to us).
    helper: Option<PathBuf>,
    /// One `launch` at a time (the foreground lock is global).
    launching: Mutex<()>,
}

impl Config {
    pub fn new(dll: Option<PathBuf>) -> Config {
        Config { dll, helper: None, launching: Mutex::new(()) }
    }

    pub fn set_helper(&mut self, helper: Option<PathBuf>) {
        self.helper = helper;
    }
}

// ---------------------------------------------------------------------------------------------
// Apps

pub struct App {
    pub id: String,
    pub pid: u32,
    /// Creation time of the process at attach: with the pid it names one process (Windows
    /// reuses pids). Checked before every command and screenshot.
    created: u64,
    hwnd: Mutex<usize>,
    /// Persistent pipe connection; reopened when it breaks. Holding the lock serializes this
    /// app's commands from all HTTP/MCP callers (the hook also serializes across clients).
    conn: Mutex<Option<File>>,
    /// Keys pressed with `key_down` and not released yet (the hook's `state` reports buttons
    /// only); released on detach and when winseatd exits.
    held_keys: Mutex<Vec<Key>>,
    /// Set when winseatd started the app with `launch`: what `detach {close: true}` may end.
    launch: Mutex<Option<LaunchRecord>>,
    /// Last owner and game cursor seen, for `status` while the pipe is busy with a long command.
    last_live: Mutex<Live>,
}

impl App {
    fn new(pid: u32, created: u64) -> App {
        App {
            id: format!("app-{pid}"),
            pid,
            created,
            hwnd: Mutex::new(0),
            conn: Mutex::new(None),
            held_keys: Mutex::new(Vec::new()),
            launch: Mutex::new(None),
            last_live: Mutex::new(Live { owner: "agent", owner_now: "agent", ..Live::default() }),
        }
    }

    /// Is the pid still the process we attached to? `not_found` "the app exited" otherwise.
    fn verify(&self) -> Result<()> {
        if win::process_creation_time(self.pid) == Some(self.created) {
            return Ok(());
        }
        Err(coded(
            Code::NotFound,
            format!("{}: the app exited (pid {} is gone or belongs to another process now); attach again", self.id, self.pid),
        ))
    }

    /// Release what the agent still holds (keys from `key_down`, buttons per `state`), then
    /// hand the app to the human (`mode human`). While other clients (another winseatd) use
    /// the hook, only our own keys are released and the mode is left to them: Ok(false).
    /// Best effort: every step is tried.
    fn release(&self) -> Result<bool> {
        self.verify()?;
        let mut errs: Vec<anyhow::Error> = Vec::new();
        let keys: Vec<Key> = lock(&self.held_keys).clone();
        for k in keys.iter().rev() {
            if let Err(e) = self.cmd(Command::KeyUp(*k)) {
                errs.push(e);
            }
        }
        let mut hand_back = true;
        match self.hook_state() {
            Ok(st) if !hand_back_on_close(st.clients) => {
                hand_back = false;
                eprintln!(
                    "winseatd: {}: {} other client(s) still use the hook; its mode stays {}",
                    self.id,
                    st.clients.saturating_sub(1),
                    st.mode
                );
            }
            Ok(st) => {
                for b in [Button::Left, Button::Right, Button::Middle] {
                    if st.buttons & b.bit() != 0 {
                        if let Err(e) = self.cmd(Command::Up(b)) {
                            errs.push(e);
                        }
                    }
                }
            }
            Err(e) => errs.push(e),
        }
        if hand_back {
            if let Err(e) = self.cmd(Command::Mode(Mode::Human)) {
                errs.push(e);
            }
        }
        match errs.into_iter().next() {
            Some(e) => Err(e),
            None => Ok(hand_back),
        }
    }

    /// Send one raw line on `conn` (the locked connection), return the raw reply line.
    fn send_raw(&self, conn: &mut Option<File>, line: &str) -> Result<String> {
        let name = win::live_pipe_name(self.pid).unwrap_or_else(|| win::pipe_name(self.pid));
        // A broken old connection fails on write; reconnect once. A failure while reading means
        // the command may have run, so it is not repeated.
        let mut attempt = 0;
        loop {
            if conn.is_none() {
                *conn = Some(win::open_pipe(self.pid, PIPE_BUSY_WAIT)?);
            }
            let f = conn.as_mut().expect("just set");
            match win::write_line(f, &name, line) {
                Ok(()) => break,
                Err(e) => {
                    *conn = None;
                    attempt += 1;
                    if attempt >= 2 {
                        return Err(e);
                    }
                }
            }
        }
        let f = conn.as_mut().expect("connected");
        match win::read_reply_line(f, &name) {
            Ok(r) => Ok(r),
            Err(e) => {
                *conn = None;
                Err(e)
            }
        }
    }

    /// Send a command (after checking the process is still the attached one); `ok [data]` →
    /// Ok(data), `err reason` → Err. Keeps `held_keys` up to date.
    fn cmd(&self, c: Command) -> Result<Option<String>> {
        let mut conn = lock(&self.conn);
        self.cmd_on(&mut conn, c)
    }

    /// [`App::cmd`] on a connection the caller has already locked.
    fn cmd_on(&self, conn: &mut Option<File>, c: Command) -> Result<Option<String>> {
        self.verify()?;
        let raw = self.send_raw(conn, &c.to_string()).code(Code::PipeFailed);
        // A key_up that may have reached the hook counts as released (never retried forever).
        if let Command::KeyUp(k) = c {
            lock(&self.held_keys).retain(|h| *h != k);
        }
        let raw = raw?;
        match Reply::parse(&raw).map_err(|e| coded(Code::Internal, format!("hook sent a bad reply: {e}")))? {
            Reply::Ok(d) => {
                if let Command::KeyDown(k) = c {
                    let mut held = lock(&self.held_keys);
                    if !held.contains(&k) {
                        held.push(k);
                    }
                }
                Ok(d)
            }
            Reply::Err(r) => Err(coded(Code::BadRequest, format!("hook refused '{c}': {r}"))),
        }
    }

    fn hook_state(&self) -> Result<StateInfo> {
        let mut conn = lock(&self.conn);
        self.state_on(&mut conn)
    }

    /// `state` on a locked connection. Every answer also refreshes the owner `status` reports
    /// while the pipe is busy.
    fn state_on(&self, conn: &mut Option<File>) -> Result<StateInfo> {
        let data = self.cmd_on(conn, Command::State)?.unwrap_or_default();
        let st = StateInfo::parse(&data).map_err(|e| coded(Code::Internal, format!("bad state reply: {e}")))?;
        let mut last = lock(&self.last_live);
        last.owner = owner_of_mode(st.mode.as_str());
        last.owner_now = if human_has_it(&st) { "human" } else { "agent" };
        Ok(st)
    }

    /// The app's main window: the one the hook reports in `state`, else the largest visible
    /// top-level window of the process. Windows with an empty client area (tray and helper
    /// windows, e.g. Slint/winit) lose to any real one; with no real one yet, the old pick stays
    /// and is looked up again on the next call.
    fn hwnd(&self) -> Result<usize> {
        let cur = *lock(&self.hwnd);
        if winutil::is_window(cur) && winutil::window_pid(cur) == self.pid && area(cur) > 0 {
            return Ok(cur);
        }
        let hook = self.hook_state().map(|s| s.hwnd as usize).unwrap_or(0);
        let hook = if winutil::is_window(hook) { hook } else { 0 };
        let largest = win::top_level_windows()
            .into_iter()
            .filter(|w| w.pid == self.pid)
            .max_by_key(|w| area(w.hwnd))
            .map(|w| w.hwnd);
        let h = match largest {
            _ if hook != 0 && area(hook) > 0 => hook,
            Some(l) if area(l) > 0 || hook == 0 => l,
            _ if hook != 0 => hook,
            _ => return Err(coded(Code::NoWindow, format!("process {} has no visible window", self.pid))),
        };
        *lock(&self.hwnd) = h;
        Ok(h)
    }
}

/// Client area in pixels; 0 when it cannot be read.
fn area(hwnd: usize) -> i64 {
    winutil::client_size(hwnd).map(|(a, b)| a.max(0) as i64 * b.max(0) as i64).unwrap_or(0)
}

impl AppOps for App {
    fn id(&self) -> &str {
        &self.id
    }

    fn pid(&self) -> u32 {
        self.pid
    }

    fn backend(&self) -> &'static str {
        "hook"
    }

    fn ownership(&self) -> Result<Ownership> {
        let st = self.hook_state()?;
        Ok(Ownership { owner: owner_name(&st), mode: st.mode.as_str(), human: human_has_it(&st) })
    }

    fn size(&self) -> Result<(i32, i32)> {
        winutil::client_size(self.hwnd()?)
    }

    fn capture(&self) -> Result<RgbImage> {
        self.verify()?;
        let hwnd = self.hwnd()?;
        capture::capture_client(hwnd).code(Code::Internal)
    }

    fn move_to(&self, x: i32, y: i32) -> Result<()> {
        self.cmd(Command::Move { x, y }).map(|_| ())
    }

    fn button(&self, button: Button, down: bool) -> Result<()> {
        self.cmd(if down { Command::Down(button) } else { Command::Up(button) }).map(|_| ())
    }

    fn click(&self, button: Button, hold_ms: u32) -> Result<()> {
        self.click_delivered(button, hold_ms).map(|_| ())
    }

    fn click_delivered(&self, button: Button, hold_ms: u32) -> Result<bool> {
        let data = self.cmd(Command::Click { button, hold_ms })?;
        Ok(says_delivered(data.as_deref()))
    }

    fn wheel(&self, amount: i64, horizontal: bool) -> Result<()> {
        let delta = wheel_delta(amount)?;
        self.cmd(Command::Wheel { delta, horizontal }).map(|_| ())
    }

    fn key_down(&self, key: Key) -> Result<()> {
        self.cmd(Command::KeyDown(key)).map(|_| ())
    }

    fn key_up(&self, key: Key) -> Result<()> {
        self.cmd(Command::KeyUp(key)).map(|_| ())
    }

    fn tap(&self, key: Key, hold_ms: u32) -> Result<()> {
        self.cmd(Command::Tap { key, hold_ms }).map(|_| ())
    }

    fn combo(&self, keys: &[Key], hold_ms: u32) -> Result<()> {
        press_combo(self, keys, hold_ms)
    }

    fn type_text(&self, text: &str, hold_ms: u32, delay: Duration) -> Result<Value> {
        let items = keys::text_to_items(text)?;
        type_items(self, &items, hold_ms, delay)?;
        Ok(typed_counts(&items))
    }

    fn set_owner(&self, owner: &str) -> Result<Value> {
        let mode = match owner {
            "agent" => Mode::Bot,
            "human" => Mode::Human,
            "auto" => Mode::Auto,
            o => bail!("bad owner {o:?} (agent, human, auto)"),
        };
        self.cmd(Command::Mode(mode))?;
        Ok(json!({ "owner": owner, "mode": mode.as_str() }))
    }

    fn state(&self) -> Result<Value> {
        let st = self.hook_state()?;
        let hwnd = self.hwnd().unwrap_or(0);
        let size = winutil::client_size(hwnd).ok();
        let owner = owner_name(&st);
        Ok(json!({
            "app_id": self.id,
            "pid": self.pid,
            "backend": "hook",
            "mode": st.mode.as_str(),
            "owner": owner,
            "cursor": { "x": st.x, "y": st.y },
            "buttons": {
                "left": st.buttons & Button::Left.bit() != 0,
                "right": st.buttons & Button::Right.bit() != 0,
                "middle": st.buttons & Button::Middle.bit() != 0,
            },
            "focus_faked": st.focus_lock,
            "alive": winutil::is_window(hwnd),
            "hwnd": hwnd,
            "size": size.map(|(w, h)| json!({ "width": w, "height": h })),
        }))
    }

    /// `state` + `gcursor` in one go, only if the pipe is free: a click with a long hold or a
    /// slow command keeps it locked, and `status` must not wait for that (last known values,
    /// `busy: true`). An older hook answers `gcursor` with `err unknown command`: no cursor.
    fn live(&self) -> Result<Live> {
        self.verify()?;
        let mut conn = match self.conn.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => {
                return Ok(Live { busy: true, ..lock(&self.last_live).clone() });
            }
        };
        self.state_on(&mut conn)?;
        let cursor = self.cmd_on(&mut conn, Command::GCursor).ok().and_then(|d| parse_xy(d.as_deref()));
        drop(conn);
        let mut last = lock(&self.last_live);
        last.game_cursor = cursor;
        Ok(last.clone())
    }

    /// Exe file name, bitness and the title of the main window (the one picked earlier, else
    /// the largest), without asking the hook.
    fn info(&self) -> Info {
        let hwnd = *lock(&self.hwnd);
        let windows = win::top_level_windows();
        let title = windows
            .iter()
            .find(|w| hwnd != 0 && w.hwnd == hwnd)
            .or_else(|| windows.iter().filter(|w| w.pid == self.pid).max_by_key(|w| area(w.hwnd)))
            .map(|w| w.title.clone());
        Info {
            exe: winutil::process_exe(self.pid).map(|p| winutil::file_name(&p).to_string()),
            title,
            bits: win::process_is_64(self.pid).ok().map(win::bits),
        }
    }

    /// Detach / winseatd exit: release held keys and buttons, then `mode human`, so the app is
    /// never left in bot mode with input held down (unless another client still drives it).
    fn close(&self) -> Value {
        let note = match self.release() {
            Ok(false) => "hook stays loaded in the app (our keys released; other clients still use it, mode left to them)",
            Ok(true) => "hook stays loaded in the app (input released, mode human)",
            Err(e) => {
                eprintln!("winseatd: releasing {} failed: {e:#}", self.id);
                "hook stays loaded in the app (input released, mode human)"
            }
        };
        *lock(&self.conn) = None;
        json!({ "note": note })
    }

    fn launched(&self) -> bool {
        lock(&self.launch).is_some()
    }

    /// WM_CLOSE to the launched tree's windows, up to 3 s, then TerminateProcess on what is
    /// left of the tree (never a process that existed before the launch).
    fn terminate(&self) -> Value {
        let Some(rec) = lock(&self.launch).clone() else {
            return json!({ "closed": false, "killed": 0 });
        };
        let c = close::close_tree(&rec);
        eprintln!("winseatd: close {}: wm_close={} killed={} left={}", self.id, c.windows, c.killed, c.left);
        let attached_alive = close::running_created(self.pid) == Some(self.created);
        let mut out = json!({ "closed": c.left == 0 && !attached_alive, "killed": c.killed });
        if c.left > 0 {
            out["left"] = json!(c.left);
        }
        out
    }
}

// ---------------------------------------------------------------------------------------------
// Platform tools

impl Core {
    pub(crate) fn list_windows(&self, a: &Args) -> Result<Output> {
        let filter = a.str("filter")?.map(|f| f.to_lowercase());
        let exe_filter = a.str("exe")?;
        let attached: BTreeSet<u32> = lock(&self.apps).values().map(|app| app.pid).collect();
        let mut out = Vec::new();
        for w in win::top_level_windows() {
            let exe = winutil::process_exe(w.pid);
            let exe_name = exe.as_deref().map(winutil::file_name).unwrap_or("");
            if let Some(f) = &filter {
                if !w.title.to_lowercase().contains(f.as_str()) && !exe_name.to_lowercase().contains(f.as_str()) {
                    continue;
                }
            }
            if let Some(q) = exe_filter {
                if !exe.as_deref().is_some_and(|p| winutil::exe_matches(q, p)) {
                    continue;
                }
            }
            let size = winutil::client_size(w.hwnd).ok();
            out.push(json!({
                "hwnd": w.hwnd,
                "pid": w.pid,
                "title": w.title,
                "exe": exe_name,
                "exe_path": exe,
                "bits": win::process_is_64(w.pid).ok().map(win::bits),
                "size": size.map(|(w, h)| json!({ "width": w, "height": h })),
                "app_id": attached.contains(&w.pid).then(|| format!("app-{}", w.pid)),
            }));
        }
        Ok(Output::of(json!({ "windows": out })))
    }

    pub(crate) fn attach(&self, a: &Args) -> Result<Output> {
        match a.str("backend")?.unwrap_or("hook") {
            "hook" => {}
            "sandbox" => return Err(coded(Code::Unsupported, "backend 'sandbox' is not implemented yet")),
            b => bail!("unknown backend {b:?}"),
        }
        let (pid, title, exe) = (a.u64("pid")?, a.str("title")?, a.str("exe")?);
        let (cmdline, child_of) = (a.str("cmdline_contains")?, a.u64("child_of")?);
        one_selector(&[
            ("pid", pid.is_some()),
            ("title", title.is_some()),
            ("exe", exe.is_some()),
            ("cmdline_contains", cmdline.is_some()),
            ("child_of", child_of.is_some()),
        ])?;
        let pid = match (pid, title, exe) {
            (Some(pid), _, _) => to_pid(pid, "pid")?,
            (None, Some(title), _) => pid_by_title(title)?,
            (None, None, Some(exe)) => pid_by_exe(exe)?,
            (None, None, None) => {
                let child_of = child_of.map(|p| to_pid(p, "child_of")).transpose()?;
                pid_by_identity(cmdline, child_of)?
            }
        };
        self.attach_pid(pid)
    }

    /// Deny-list, inject if needed, register. Shared by `attach` and `launch`. One process
    /// handle serves the deny check, the identity and the injection, so the pid cannot be
    /// reused by another process in between.
    fn attach_pid(&self, pid: u32) -> Result<Output> {
        let process = win::Process::open(pid).map_err(|e| coded(Code::NotFound, format!("{e:#}")))?;
        // Always, even when the hook is already loaded or the app is already attached.
        deny::check(&process)?;
        let created = process.creation_time().code(Code::NotFound)?;
        let id = format!("app-{pid}");
        let existing = lock(&self.apps).get(&id).cloned();
        if let Some(app) = existing {
            if app.created == created {
                return attach_reply(&app, false, true);
            }
            // The pid belongs to a new process now: the old entry goes.
            let mut apps = lock(&self.apps);
            if apps.get(&id).is_some_and(|a| Arc::ptr_eq(a, &app)) {
                apps.remove(&id);
            }
        }
        // Not holding the registry lock while injecting (may take seconds). Same steps as
        // winseat_core::ensure_injected, split up so every failure gets its own code.
        let injected = if win::live_pipe_name(pid).is_some() {
            false
        } else {
            let target64 = process.is_64().code(Code::NotFound)?;
            if target64 == win::SELF_IS_64 {
                winseat_core::check_inject_target(&process).code(Code::BitnessMismatch)?;
                let dll = winseat_core::resolve_dll(self.cfg.dll.clone()).code(Code::InjectFailed)?;
                winseat_core::inject_and_wait(&process, &dll).code(Code::InjectFailed)?;
            } else {
                // One daemon for both bitnesses: the other-bitness winseat.exe injects, and we
                // talk to the hook over its pipe like any other (pipes work across bitness).
                let helper = winseat_core::other_bitness_helper(self.cfg.helper.as_deref())
                    .code(Code::BitnessMismatch)?;
                winseat_core::inject_via_helper(pid, &helper).code(Code::InjectFailed)?;
                eprintln!("winseatd: injected pid {pid} via {}", helper.display());
            }
            true
        };
        let app = Arc::new(App::new(pid, created));
        let st = app.hook_state().context("the hook pipe exists but does not answer `state`")?;
        if !injected {
            // A hook loaded earlier may have been detached (`winseat send detach`, or a detach
            // deferred until its last client left): turn it back on. `attach` on a live hook
            // changes nothing, and it cancels a detach that is still pending.
            if let Err(e) = app.cmd(Command::Attach) {
                eprintln!("winseatd: attach {}: the hook refused `attach`: {e:#}", app.id);
            }
        }
        drop(process);
        let app = {
            let mut apps = lock(&self.apps);
            apps.entry(id).or_insert(app).clone()
        };
        let warning = shared_hook_warning(st.clients);
        if let Some(w) = &warning {
            eprintln!("winseatd: attach {}: warning: {w}", app.id);
        }
        let mut out = attach_reply(&app, injected, false)?;
        if let Some(w) = warning {
            out.data.insert("warning".into(), json!(w));
        }
        Ok(out)
    }

    /// `launch {command, env?, cwd?, find?}`: start the app without activating it, wait for its
    /// window (own pid, a descendant, or `find.cmdline_contains`), then attach.
    /// `launch {early: true}`: inject the hook into the frozen, just-created process `pid` and
    /// wait until its pipe is up (all hooks installed). The exe was already checked against the
    /// deny list by name; its modules cannot be listed yet (only the exe and ntdll exist), so the
    /// full check runs again on attach, once the app runs.
    fn inject_early(&self, pid: u32) -> Result<()> {
        let process = win::Process::open(pid).code(Code::NotFound)?;
        if process.is_64().code(Code::NotFound)? == win::SELF_IS_64 {
            deny::check_early(&process)?;
            let dll = winseat_core::resolve_dll(self.cfg.dll.clone()).code(Code::InjectFailed)?;
            winseat_core::inject_and_wait(&process, &dll).code(Code::InjectFailed)?;
        } else {
            let helper = winseat_core::other_bitness_helper(self.cfg.helper.as_deref()).code(Code::InjectFailed)?;
            winseat_core::inject_via_helper_early(pid, &helper).code(Code::InjectFailed)?;
        }
        eprintln!("winseatd: early injection into pid {pid} done");
        Ok(())
    }

    pub(crate) fn launch(&self, a: &Args) -> Result<Output> {
        if a.get("width").is_some() || a.get("height").is_some() {
            bail!("width/height are for Linux seats; on Windows the app opens its own window");
        }
        let mut spec = procs::parse_launch(a.get("command"), a.get("env"), a.get("cwd"), a.get("find"))?;
        let early = a.bool("early")?.unwrap_or(false);
        if early {
            // Tells the hook to load DirectInput itself, so its hooks are in before the app's own
            // first DirectInput call.
            spec.env.retain(|(k, _)| !k.eq_ignore_ascii_case(EARLY_ENV));
            spec.env.push((EARLY_ENV.to_string(), "1".to_string()));
        }
        if let Some(cwd) = spec.cwd.as_deref().filter(|c| !std::path::Path::new(c).is_dir()) {
            bail!("cwd {cwd:?} is not a directory");
        }
        deny::check_launch(&spec.argv[0])?;
        let _one_at_a_time = lock(&self.cfg.launching);
        // Where the foreground was: given back if the new app takes it anyway (below).
        let prev_fg = launch::foreground_window();
        let fg_lock = launch::ForegroundLock::lock();
        // Pids alive before the spawn cannot be its descendants (guards against pid reuse).
        let before: BTreeSet<u32> = winutil::process_parents().into_iter().map(|(p, _)| p).collect();
        let (launched, launched_created, main_thread) = launch::spawn(&spec, early)?;
        eprintln!(
            "winseatd: launch pid={launched}{} command={}",
            if early { " early" } else { "" },
            winutil::isolate(&procs::command_line(&spec.argv))
        );
        if let Some(main_thread) = main_thread {
            // The hook goes in while the app is still frozen; the app runs (main_thread dropped
            // or resumed) whatever the outcome, and an error names the running pid.
            let injected = self.inject_early(launched);
            main_thread.resume();
            injected.with_context(|| format!("launched pid {launched} (it keeps running), but early injection failed"))?;
        }
        let deadline = Instant::now() + Duration::from_millis(spec.timeout_ms);
        // Parent links seen so far: a child keeps linking after its parent exits.
        let mut parents: BTreeMap<u32, u32> = BTreeMap::new();
        let pid = loop {
            parents.extend(winutil::process_parents().into_iter().filter(|(p, _)| !before.contains(p)));
            let pairs: Vec<(u32, u32)> = parents.iter().map(|(p, pp)| (*p, *pp)).collect();
            let desc = procs::descendants(launched, &pairs);
            let cands: Vec<Candidate> = windowed_procs()
                .into_iter()
                .filter(|c| {
                    c.pid == launched
                        || desc.contains(&c.pid)
                        // Only processes started after the spawn: an older one (say, the
                        // owner's own browser) must never be picked up by its command line.
                        || (!before.contains(&c.pid)
                            && spec.find.as_deref().is_some_and(|f| procs::cmdline_matches(&c.cmdline, f)))
                })
                .collect();
            // Wait for a window with a real client area: some apps (Slint/winit with a tray
            // icon) show an empty helper window first. At the deadline any window will do.
            let real: Vec<Candidate> = cands.iter().filter(|c| c.area > 0).cloned().collect();
            let pick = match procs::pick(&real) {
                Pick::None if Instant::now() < deadline => Pick::None,
                Pick::None => procs::pick(&cands),
                p => p,
            };
            match pick {
                Pick::One(pid) => break pid,
                Pick::Many(pids) => {
                    return Err(coded_with(
                        Code::BadRequest,
                        format!("launched pid {launched}, but several processes have a matching window (pids {}); attach by pid", join(&pids)),
                        json!({ "launched_pid": launched, "pids": pids }),
                    ));
                }
                Pick::None if Instant::now() >= deadline => {
                    return Err(coded_with(
                        Code::Timeout,
                        format!(
                            "launched pid {launched}, but no visible window of it{} appeared within {} ms",
                            if spec.find.is_some() {
                                ", its children or a process matching find.cmdline_contains"
                            } else {
                                " or its children"
                            },
                            spec.timeout_ms
                        ),
                        json!({ "launched_pid": launched }),
                    ));
                }
                Pick::None => std::thread::sleep(LAUNCH_POLL),
            }
        };
        let attached = self.attach_pid(pid);
        if early && attached.as_ref().is_err_and(|e| crate::error::code_of(e) == Code::Denied) {
            // Early injection checked only names and bundled files; the full check on the
            // running app (its loaded modules) denied it. The hook is already inside, so end
            // what we started instead of leaving it running.
            for p in [pid, launched] {
                if let Some(c) = close::running_created(p) {
                    close::kill(p, c);
                }
            }
            eprintln!("winseatd: early launch pid={launched} denied on attach; ended it");
        }
        let mut out = attached.with_context(|| format!("launched pid {launched}"))?;
        out.data.insert("launched_pid".into(), json!(launched));
        // What `detach {close: true}` may end later: the launched pid, the attached one and the
        // descendants seen so far, with their creation times.
        let mut rec = LaunchRecord::new(launched, launched_created, before.clone());
        parents.extend(winutil::process_parents().into_iter().filter(|(p, _)| !before.contains(p)));
        let pairs: Vec<(u32, u32)> = parents.iter().map(|(p, pp)| (*p, *pp)).collect();
        for p in procs::descendants(launched, &pairs).into_iter().chain([pid]) {
            rec.remember(p, close::running_created(p));
        }
        if let Some(app) = lock(&self.apps).get(&format!("app-{pid}")) {
            *lock(&app.launch) = Some(rec);
        }
        // Keep the foreground locked a little longer: a launcher process without our hook (or the
        // app's first-run window) may still try to take focus right after start (seen with Firefox).
        std::thread::sleep(LAUNCH_SETTLE);
        // The lock does not cover everything (a process started by the foreground process may
        // activate its first window before the hook is in; seen with Edge): if the app took the
        // foreground, its hook hands it back. Unlocked first, so the hand-over is allowed.
        drop(fg_lock);
        let app = lock(&self.apps).get(&format!("app-{pid}")).cloned();
        let mut returned = false;
        if let Some(app) = app {
            returned = give_focus_back(&app, launched, prev_fg, &before, &mut parents);
            // Edge may activate late: once more.
            std::thread::sleep(LAUNCH_REFOCUS_AGAIN);
            returned |= give_focus_back(&app, launched, prev_fg, &before, &mut parents);
        }
        out.data.insert("focus_returned".into(), json!(returned));
        Ok(out)
    }

    /// `view` (watch a seat over VNC) exists only for Linux seats; Windows apps are on screen.
    pub(crate) fn view(&self, _a: &Args) -> Result<Output> {
        Err(coded(Code::Unsupported, "view is only for Linux seats; on Windows the app window is on your desktop"))
    }
}

/// `launch`: if the foreground window belongs to the attached app or a process started by the
/// launch, ask the app's hook (`focus_to`) to give it back to `prev`. Returns whether the hook
/// did. An older hook (`err unknown command`) or any other failure counts as not given.
fn give_focus_back(
    app: &App,
    launched: u32,
    prev: usize,
    before: &BTreeSet<u32>,
    parents: &mut BTreeMap<u32, u32>,
) -> bool {
    if !winutil::is_window(prev) {
        return false;
    }
    let fg = launch::foreground_window();
    if fg == 0 || fg == prev {
        return false;
    }
    let fg_pid = winutil::window_pid(fg);
    parents.extend(winutil::process_parents().into_iter().filter(|(p, _)| !before.contains(p)));
    let pairs: Vec<(u32, u32)> = parents.iter().map(|(p, pp)| (*p, *pp)).collect();
    let ours = fg_pid == app.pid
        || fg_pid == launched
        || (!before.contains(&fg_pid) && procs::descendants(launched, &pairs).contains(&fg_pid));
    if !ours {
        return false;
    }
    let gave = match app.cmd(Command::FocusTo(prev as u64)) {
        Ok(data) => data.as_deref() == Some("gave=1"),
        Err(e) if format!("{e:#}").contains("unknown command") => {
            eprintln!("winseatd: launch: {}: hook too old for focus_to", app.id);
            false
        }
        Err(e) => {
            eprintln!("winseatd: launch: {}: focus_to failed: {e:#}", app.id);
            false
        }
    };
    eprintln!("winseatd: launch: {} foreground taken by pid {fg_pid}; given back: {gave}", app.id);
    gave
}

fn attach_reply(app: &App, injected: bool, already: bool) -> Result<Output> {
    let hwnd = app.hwnd()?;
    let (w, h) = winutil::client_size(hwnd).unwrap_or((0, 0));
    let title = win::top_level_windows().into_iter().find(|t| t.hwnd == hwnd).map(|t| t.title);
    let exe = winutil::process_exe(app.pid);
    eprintln!(
        "winseatd: attach {} exe={} title={} backend=hook injected={injected}{}",
        app.id,
        exe.as_deref().map(winutil::file_name).unwrap_or("?"),
        winutil::isolate(title.as_deref().unwrap_or("")),
        if already { " already_attached=true" } else { "" },
    );
    Ok(Output::of(json!({
        "app_id": app.id,
        "pid": app.pid,
        "backend": "hook",
        "pipe": win::pipe_name(app.pid),
        "hwnd": hwnd,
        "title": title,
        "size": { "width": w, "height": h },
        "injected": injected,
        "already_attached": already,
    })))
}

/// `owner` as reported by `state`: auto mode is the agent's while the hook fakes focus.
fn owner_name(st: &StateInfo) -> &'static str {
    match st.mode {
        Mode::Bot => "agent",
        Mode::Human => "human",
        Mode::Auto if st.focus_lock => "agent",
        Mode::Auto => "human",
    }
}

/// Does the human own the app, so input tools must refuse? Mode `human`, or mode `auto` after
/// the person took the window. Auto mode before the hook has found the game window
/// (`hwnd == 0`) is not counted as the human's: nobody can have taken a window not found yet.
fn human_has_it(st: &StateInfo) -> bool {
    match st.mode {
        Mode::Bot => false,
        Mode::Human => true,
        Mode::Auto => !st.focus_lock && st.hwnd != 0,
    }
}

/// On detach / exit: give the app back to the human (`mode human`, buttons up)? Only when we are
/// the hook's last client; `clients` is the count from `state` (us included; 0 = an older hook
/// that does not report it, treated as "only us").
fn hand_back_on_close(clients: u32) -> bool {
    clients <= 1
}

/// `attach` to a hook that other clients (another winseatd, another agent) already use: they
/// share its mode, so either can take the app from the other.
fn shared_hook_warning(clients: u32) -> Option<String> {
    let others = clients.saturating_sub(1);
    (others > 0).then(|| {
        format!(
            "{others} other client(s) already use this app's hook (another winseatd or agent?); \
             they share its owner/mode, so one can take the app from the other"
        )
    })
}

fn pid_by_title(title: &str) -> Result<u32> {
    if title.trim().is_empty() {
        bail!("title must not be empty");
    }
    let matches = winseat_core::windows_matching_title(title);
    let pids: BTreeSet<u32> = matches.iter().map(|w| w.pid).collect();
    match pids.len() {
        0 => Err(coded(Code::NotFound, format!("no visible top-level window title contains {title:?}"))),
        1 => Ok(*pids.iter().next().expect("one pid")),
        n => {
            let list: Vec<String> = matches.iter().map(|w| format!("pid={} {:?}", w.pid, w.title)).collect();
            bail!("{n} processes have a window matching {title:?}; attach by pid: {}", list.join("; "))
        }
    }
}

/// The one process with a visible top-level window whose exe matches `exe` (file name or full
/// path, case-insensitive; see `winutil::exe_matches`). Several processes → bad_request listing
/// the pids.
fn pid_by_exe(exe: &str) -> Result<u32> {
    if exe.trim().is_empty() {
        bail!("exe must not be empty");
    }
    let me = std::process::id();
    let mut seen: BTreeMap<u32, bool> = BTreeMap::new();
    for w in win::top_level_windows() {
        if w.pid == me || seen.contains_key(&w.pid) {
            continue;
        }
        let hit = winutil::process_exe(w.pid).is_some_and(|p| winutil::exe_matches(exe, &p));
        seen.insert(w.pid, hit);
    }
    let pids: Vec<u32> = seen.into_iter().filter(|(_, hit)| *hit).map(|(pid, _)| pid).collect();
    match pids.as_slice() {
        [] => Err(coded(Code::NotFound, format!("no process running {exe:?} has a visible window"))),
        [pid] => Ok(*pid),
        many => Err(coded(
            Code::BadRequest,
            format!("{} processes run {exe:?} (pids {}); attach by pid", many.len(), join(many)),
        )),
    }
}

/// `attach` takes exactly one way of naming the process; more than one → bad_request. (None
/// given is reported by the identity lookup, which lists them all.)
fn one_selector(given: &[(&str, bool)]) -> Result<()> {
    let names: Vec<&str> = given.iter().filter(|(_, g)| *g).map(|(n, _)| *n).collect();
    if names.len() > 1 {
        return Err(coded(
            Code::BadRequest,
            format!("give only one of pid, title, exe, cmdline_contains, child_of (got {})", names.join(", ")),
        ));
    }
    Ok(())
}

fn join(pids: &[u32]) -> String {
    pids.iter().map(u32::to_string).collect::<Vec<_>>().join(", ")
}

fn to_pid(v: u64, what: &str) -> Result<u32> {
    u32::try_from(v).ok().filter(|p| *p != 0).ok_or_else(|| anyhow!("bad {what} {v}"))
}

/// Processes (other than winseatd) with a visible top-level window: largest client area and
/// command line of each.
fn windowed_procs() -> Vec<Candidate> {
    let me = std::process::id();
    let mut area: BTreeMap<u32, i64> = BTreeMap::new();
    for w in win::top_level_windows() {
        if w.pid == me {
            continue;
        }
        let a = winutil::client_size(w.hwnd).map(|(x, y)| x as i64 * y as i64).unwrap_or(0);
        let e = area.entry(w.pid).or_insert(0);
        *e = (*e).max(a);
    }
    area.into_iter()
        .map(|(pid, area)| Candidate { pid, area, cmdline: winutil::process_cmdline(pid).unwrap_or_default() })
        .collect()
}

/// `attach {cmdline_contains | child_of}` (one of them; [`one_selector`] refuses both): the
/// windowed process matching it, after the tie-break in [`procs::pick`].
fn pid_by_identity(cmdline: Option<&str>, child_of: Option<u32>) -> Result<u32> {
    if cmdline.is_none() && child_of.is_none() {
        bail!("give pid, title, exe, cmdline_contains or child_of");
    }
    if cmdline.is_some_and(|c| c.trim().is_empty()) {
        bail!("cmdline_contains must not be empty");
    }
    let desc = child_of.map(|root| procs::descendants(root, &winutil::process_parents()));
    let cands: Vec<Candidate> = windowed_procs()
        .into_iter()
        .filter(|c| cmdline.is_none_or(|t| procs::cmdline_matches(&c.cmdline, t)))
        .filter(|c| desc.as_ref().is_none_or(|d| d.contains(&c.pid)))
        .collect();
    let what = match (cmdline, child_of) {
        (Some(t), Some(p)) => format!("whose command line contains {t:?} and that descends from pid {p}"),
        (Some(t), None) => format!("whose command line contains {t:?}"),
        (None, Some(p)) => format!("that descends from pid {p}"),
        (None, None) => unreachable!("checked above"),
    };
    match procs::pick(&cands) {
        Pick::One(pid) => Ok(pid),
        Pick::None => Err(coded(Code::NotFound, format!("no process with a visible window {what}"))),
        Pick::Many(pids) => Err(coded(
            Code::BadRequest,
            format!("several processes with a visible window {what} (pids {}); attach by pid", join(&pids)),
        )),
    }
}

/// Modifiers down in order, last key tapped, modifiers up in reverse; modifiers are released
/// even when a step fails.
fn press_combo(app: &App, combo: &[Key], hold_ms: u32) -> Result<()> {
    let (last, mods) = combo.split_last().ok_or_else(|| anyhow!("empty key combo"))?;
    let mut down = Vec::new();
    let r = (|| -> Result<()> {
        for m in mods {
            app.cmd(Command::KeyDown(*m))?;
            down.push(*m);
        }
        app.cmd(Command::Tap { key: *last, hold_ms })?;
        Ok(())
    })();
    let mut release_err = None;
    for m in down.iter().rev() {
        if let Err(e) = app.cmd(Command::KeyUp(*m)) {
            if release_err.is_none() {
                release_err = Some(e);
            }
        }
    }
    r?;
    release_err.map_or(Ok(()), Err)
}

/// Type items in order: strokes as key taps (Shift held across consecutive shifted
/// characters), other characters as `char U+XXXX`. Shift is released before a `char` and always
/// at the end. `delay` is a pause between items.
fn type_items(app: &App, items: &[keys::TextItem], hold_ms: u32, delay: Duration) -> Result<()> {
    let shift = Key::by_name("shift").expect("shift is in the key table");
    let mut shift_down = false;
    let r = (|| -> Result<()> {
        for (i, item) in items.iter().enumerate() {
            if i > 0 && !delay.is_zero() {
                std::thread::sleep(delay);
            }
            let want_shift = matches!(item, keys::TextItem::Stroke(s) if s.shift);
            if want_shift != shift_down {
                app.cmd(if want_shift { Command::KeyDown(shift) } else { Command::KeyUp(shift) })?;
                shift_down = want_shift;
            }
            match item {
                keys::TextItem::Stroke(s) => app.cmd(Command::Tap { key: s.key, hold_ms })?,
                keys::TextItem::Char(c) => app.cmd(Command::Char(*c))?,
            };
        }
        Ok(())
    })();
    if shift_down {
        let up = app.cmd(Command::KeyUp(shift));
        r?;
        return up.map(|_| ());
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ownership() {
        let st = |mode, focus_lock, hwnd| StateInfo { mode, x: 0, y: 0, buttons: 0, focus_lock, hwnd, clients: 0 };
        assert!(!human_has_it(&st(Mode::Bot, true, 1)));
        assert!(!human_has_it(&st(Mode::Bot, false, 0)));
        assert!(human_has_it(&st(Mode::Human, false, 1)));
        assert!(human_has_it(&st(Mode::Human, false, 0)));
        assert!(!human_has_it(&st(Mode::Auto, true, 1)));
        assert!(human_has_it(&st(Mode::Auto, false, 1)));
        // Auto before the hook found the window: nobody took it yet.
        assert!(!human_has_it(&st(Mode::Auto, false, 0)));
        assert_eq!(owner_name(&st(Mode::Auto, false, 1)), "human");
        assert_eq!(owner_name(&st(Mode::Auto, true, 1)), "agent");
        // `status` names the configured mode the way set_owner takes it.
        for (mode, api) in [(Mode::Bot, "agent"), (Mode::Auto, "auto"), (Mode::Human, "human")] {
            assert_eq!(owner_of_mode(mode.as_str()), api);
        }
    }

    #[test]
    fn shared_hook() {
        // Only us (or an older hook that does not count): hand back, no warning.
        assert!(hand_back_on_close(0));
        assert!(hand_back_on_close(1));
        assert_eq!(shared_hook_warning(0), None);
        assert_eq!(shared_hook_warning(1), None);
        // Another winseatd is connected: leave the mode to it, warn on attach.
        assert!(!hand_back_on_close(2));
        let w = shared_hook_warning(3).unwrap();
        assert!(w.starts_with("2 other client(s)"), "{w}");
    }

    #[test]
    fn selectors() {
        use crate::error::code_of;
        assert!(one_selector(&[("pid", false), ("title", false)]).is_ok());
        assert!(one_selector(&[("pid", true), ("title", false), ("exe", false)]).is_ok());
        let e = one_selector(&[("pid", true), ("title", true), ("exe", false)]).unwrap_err();
        assert_eq!(code_of(&e), Code::BadRequest);
        assert!(e.to_string().contains("pid, title"), "{e}");
        let core = Core::new(None);
        let code = |args: Value| code_of(&core.call("attach", &args).unwrap_err());
        // Refused before anything is looked up, whatever the values.
        assert_eq!(code(json!({"pid": std::process::id(), "title": "x"})), Code::BadRequest);
        assert_eq!(code(json!({"exe": "notepad.exe", "title": "x"})), Code::BadRequest);
        assert_eq!(code(json!({"cmdline_contains": "x", "child_of": 4})), Code::BadRequest);
        assert_eq!(code(json!({"pid": 4, "child_of": 4})), Code::BadRequest);
    }

    #[test]
    fn attach_error_codes() {
        use crate::error::code_of;
        let core = Core::new(None);
        let code = |tool: &str, args: Value| code_of(&core.call(tool, &args).unwrap_err());
        assert_eq!(code("attach", json!({"backend": "sandbox", "pid": 4})), Code::Unsupported);
        assert_eq!(code("attach", json!({"backend": "nope", "pid": 4})), Code::BadRequest);
        assert_eq!(code("attach", json!({})), Code::BadRequest);
        assert_eq!(code("attach", json!({"pid": 0})), Code::BadRequest);
        assert_eq!(code("attach", json!({"pid": std::process::id()})), Code::Denied);
        assert_eq!(code("attach", json!({"exe": "no-such-program-1f3a.exe"})), Code::NotFound);
        assert_eq!(code("attach", json!({"title": "no such window title 1f3a9c"})), Code::NotFound);
        assert_eq!(code("attach", json!({"cmdline_contains": "no such cmdline 1f3a9c"})), Code::NotFound);
        assert_eq!(code("attach", json!({"cmdline_contains": " "})), Code::BadRequest);
        assert_eq!(code("attach", json!({"child_of": 0})), Code::BadRequest);
        assert_eq!(code("attach", json!({"child_of": 0xFFFF_FFF0u32})), Code::NotFound);
        // launch: everything here fails before anything is started.
        assert_eq!(code("launch", json!({})), Code::BadRequest);
        assert_eq!(code("launch", json!({"command": "notepad.exe"})), Code::BadRequest);
        assert_eq!(code("launch", json!({"command": ["notepad.exe"], "width": 800})), Code::BadRequest);
        assert_eq!(code("launch", json!({"command": ["notepad.exe"], "find": {"pid": 1}})), Code::BadRequest);
        assert_eq!(code("launch", json!({"command": ["notepad.exe"], "cwd": "Z:\\no\\such\\dir 1f3a"})), Code::BadRequest);
        assert_eq!(code("launch", json!({"command": ["Wow.exe"]})), Code::Denied);
        assert_eq!(code("launch", json!({"command": [r"C:\Games\wow"]})), Code::Denied);
        assert_eq!(code("view", json!({"app_id": "app-1"})), Code::Unsupported);
    }
}
