//! The core both doors (HTTP, MCP) call: apps, the device pool and every OS-independent tool
//! handler. Per-app work goes through [`AppOps`]; platform tools (`list_windows`, `attach`,
//! `launch`, `view`) are `impl Core` blocks in `winos` / `linux`.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use base64::Engine as _;
use serde_json::{Map, Value, json};
use winseat_proto::{Button, DEFAULT_HOLD_MS, Key, MAX_HOLD_MS};

use crate::backend::{AppOps, Info, Live};
use crate::devices::{DevicePool, Kind};
use crate::error::{Code, CodeExt, coded, coded_with};
use crate::{capture, keys, tools};

#[cfg(target_os = "linux")]
pub(crate) use crate::linux as platform;
#[cfg(target_os = "macos")]
pub(crate) use crate::macos as platform;
#[cfg(windows)]
pub(crate) use crate::winos as platform;

/// The platform's app type (Windows: hook pipe; Linux: headless sway seat; macOS: events
/// posted to the process).
pub(crate) type App = platform::App;

/// wait_idle: default / maximum timeout, default quiet period, poll interval, fingerprint size.
const IDLE_DEFAULT_TIMEOUT_MS: u64 = 10_000;
const IDLE_MAX_TIMEOUT_MS: u64 = 60_000;
const IDLE_DEFAULT_QUIET_MS: u64 = 500;
const IDLE_POLL: Duration = Duration::from_millis(100);
const IDLE_THUMB_SIDE: u32 = 64;

/// Wait after a cursor move before pressing, so a game polling once per frame sees the new
/// position first (~one frame).
const SETTLE: Duration = Duration::from_millis(50);
const MAX_TEXT: usize = 2000;
/// Upper bound for the time one input call may take (key holds + pauses), so a call cannot
/// keep an app busy for minutes; longer requests are `bad_request`.
const MAX_CALL_MS: u64 = 60_000;
/// Only the Windows hook lets the human take an app over mid-call (elsewhere the owner is
/// always the agent), so only there are long calls split and the owner re-checked per step.
const OWNER_CAN_CHANGE: bool = cfg!(windows);
/// `type_text` is sent in pieces of this many characters, the owner checked before each.
/// Elsewhere one piece: every extra piece costs (e.g. a new `wtype` run on Linux).
const TEXT_CHUNK: usize = if OWNER_CAN_CHANGE { 1 } else { MAX_TEXT };
/// Does `hold_ms` apply to each typed key? (Windows hook: yes; wtype / CGEvent: no.)
const TEXT_HOLD_APPLIES: bool = cfg!(windows);
/// Upper bound for `type_text` delay_ms (pause between characters).
const MAX_TEXT_DELAY_MS: u64 = 1000;
/// Upper bound for `scroll` amount (notches); 100 × 120 still fits the 16-bit wheel delta.
const MAX_SCROLL: i64 = 100;
/// One wheel notch (WHEEL_DELTA).
const WHEEL_DELTA: i64 = 120;
/// `status` actions_per_s: input calls started within this window, per second.
const RATE_WINDOW: Duration = Duration::from_secs(5);

#[cfg(not(target_os = "linux"))]
const APP_HINT: &str = "attach first; list_apps shows attached apps";
#[cfg(target_os = "linux")]
const APP_HINT: &str = "launch first; list_apps shows the running apps";

/// Result of a tool: a JSON object, plus an image for `screenshot`.
#[derive(Debug)]
pub struct Output {
    pub data: Map<String, Value>,
    pub image: Option<Image>,
}

#[derive(Debug)]
pub struct Image {
    pub mime: &'static str,
    pub base64: String,
}

impl Output {
    pub(crate) fn ok() -> Output {
        Output { data: Map::new(), image: None }
    }

    pub(crate) fn of(v: Value) -> Output {
        match v {
            Value::Object(m) => Output { data: m, image: None },
            other => {
                let mut m = Map::new();
                m.insert("result".into(), other);
                Output { data: m, image: None }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Coordinates

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Space {
    Px,
    Grid,
}

impl Space {
    pub fn parse(s: Option<&str>) -> Result<Space> {
        match s.map(|s| s.to_ascii_lowercase()) {
            None => Ok(Space::Px),
            Some(s) if s == "px" => Ok(Space::Px),
            Some(s) if s == "grid" => Ok(Space::Grid),
            Some(s) => bail!("bad space {s:?} (px or grid)"),
        }
    }
}

/// Grid value 0..=1000 → pixel 0..extent-1 (1000 maps to the last pixel, 500 to the middle).
pub fn grid_to_px(g: f64, extent: i32) -> i32 {
    if extent <= 0 {
        return 0;
    }
    let v = (g.clamp(0.0, 1000.0) * extent as f64 / 1000.0).floor() as i32;
    v.min(extent - 1)
}

/// Convert a point in `space` to client pixels. `size` is the client size (only used for grid).
pub fn to_px(space: Space, x: f64, y: f64, size: (i32, i32)) -> Result<(i32, i32)> {
    if !x.is_finite() || !y.is_finite() {
        bail!("coordinates must be finite numbers");
    }
    match space {
        Space::Px => {
            if x.abs() > 1e6 || y.abs() > 1e6 {
                bail!("pixel coordinates out of range");
            }
            Ok((x.round() as i32, y.round() as i32))
        }
        Space::Grid => {
            if !(0.0..=1000.0).contains(&x) || !(0.0..=1000.0).contains(&y) {
                bail!("grid coordinates must be within 0..1000 (got {x}, {y})");
            }
            if size.0 <= 0 || size.1 <= 0 {
                bail!("window has an empty client area; grid coordinates cannot be converted");
            }
            Ok((grid_to_px(x, size.0), grid_to_px(y, size.1)))
        }
    }
}

/// A point from the arguments `xk`,`yk` (+ `space`) in the app's client pixels.
fn point(app: &App, a: &Args, xk: &str, yk: &str) -> Result<(i32, i32)> {
    let space = Space::parse(a.str("space")?)?;
    let (x, y) = (a.req_f64(xk)?, a.req_f64(yk)?);
    let size = if space == Space::Grid { app.size()? } else { (0, 0) };
    to_px(space, x, y, size)
}

/// Optional `x`,`y`: both or neither. When given, the cursor is moved there first.
fn move_if_given(app: &App, a: &Args) -> Result<Option<(i32, i32)>> {
    let pos = match (a.get("x"), a.get("y")) {
        (None, None) => return Ok(None),
        (Some(_), Some(_)) => point(app, a, "x", "y")?,
        _ => bail!("give both x and y, or neither"),
    };
    app.move_to(pos.0, pos.1)?;
    std::thread::sleep(SETTLE);
    Ok(Some(pos))
}

// ---------------------------------------------------------------------------------------------
// Argument helpers

pub struct Args<'a>(pub(crate) &'a Map<String, Value>);

impl<'a> Args<'a> {
    /// The raw value of `k` (None when missing or null).
    pub(crate) fn get(&self, k: &str) -> Option<&'a Value> {
        self.0.get(k).filter(|v| !v.is_null())
    }
    pub(crate) fn str(&self, k: &str) -> Result<Option<&'a str>> {
        match self.get(k) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.as_str())),
            Some(_) => bail!("{k} must be a string"),
        }
    }
    pub(crate) fn req_str(&self, k: &str) -> Result<&'a str> {
        self.str(k)?.ok_or_else(|| anyhow!("missing {k}"))
    }
    fn f64(&self, k: &str) -> Result<Option<f64>> {
        match self.get(k) {
            None => Ok(None),
            Some(v) => v.as_f64().map(Some).ok_or_else(|| anyhow!("{k} must be a number")),
        }
    }
    fn req_f64(&self, k: &str) -> Result<f64> {
        self.f64(k)?.ok_or_else(|| anyhow!("missing {k}"))
    }
    pub(crate) fn u64(&self, k: &str) -> Result<Option<u64>> {
        match self.get(k) {
            None => Ok(None),
            Some(v) => v.as_u64().map(Some).ok_or_else(|| anyhow!("{k} must be a non-negative integer")),
        }
    }
    fn i64(&self, k: &str) -> Result<Option<i64>> {
        match self.get(k) {
            None => Ok(None),
            Some(v) => v.as_i64().map(Some).ok_or_else(|| anyhow!("{k} must be an integer")),
        }
    }
    pub(crate) fn bool(&self, k: &str) -> Result<Option<bool>> {
        match self.get(k) {
            None => Ok(None),
            Some(v) => v.as_bool().map(Some).ok_or_else(|| anyhow!("{k} must be true or false")),
        }
    }
    fn hold(&self, default: u32) -> Result<u32> {
        match self.u64("hold_ms")? {
            None => Ok(default),
            Some(v) if v <= MAX_HOLD_MS as u64 => Ok(v as u32),
            Some(v) => bail!("hold_ms {v} is too long (max {MAX_HOLD_MS})"),
        }
    }
    fn button(&self) -> Result<Button> {
        match self.str("button")? {
            None => Ok(Button::Left),
            Some(s) => Button::parse(s).ok_or_else(|| anyhow!("bad button {s:?} (left, right, middle)")),
        }
    }
    fn key(&self, k: &str) -> Result<Key> {
        let s = self.req_str(k)?;
        Key::parse(s).map_err(|e| anyhow!("{e}"))
    }
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One input call in progress (see [`Core::input`]).
struct Call<'a> {
    app: &'a App,
    tool: &'a str,
    /// `force: true`, or `key_up`: never refused.
    unchecked: bool,
}

impl Call<'_> {
    /// Refuse (`refused`) while the human owns the app. `progress` = extra reply fields telling
    /// how much of the call was already sent (empty before the first step).
    fn check(&self, progress: Value) -> Result<()> {
        if self.unchecked {
            return Ok(());
        }
        let own = self.app.ownership()?;
        if !own.human {
            return Ok(());
        }
        let started = progress.as_object().is_some_and(|m| !m.is_empty());
        eprintln!(
            "winseatd: refused {} {} owner=human mode={}{}",
            self.tool,
            self.app.id(),
            own.mode,
            if started { " (mid-call)" } else { "" }
        );
        let msg = if started {
            format!(
                "the human took over {} (mode {}) during {}; the rest was not sent. Retry later (wait_idle), or pass force:true",
                self.app.id(),
                own.mode,
                self.tool
            )
        } else {
            format!(
                "the human owns {} right now (mode {}); input not sent. Retry later (wait_idle), or pass force:true",
                self.app.id(),
                own.mode
            )
        };
        let mut data = json!({ "owner": "human", "mode": own.mode });
        if let (Some(d), Value::Object(p)) = (data.as_object_mut(), progress) {
            d.extend(p);
        }
        Err(coded_with(Code::Refused, msg, data))
    }
}

/// Split `text` into pieces of about `max` characters, cutting only before an ASCII character
/// (never inside a run of other characters, so combining marks and ZWJ emoji sequences stay
/// whole). Concatenated, the pieces are `text` again.
pub(crate) fn text_chunks(text: &str, max: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut count) = (0usize, 0usize);
    for (i, ch) in text.char_indices() {
        if count >= max && ch.is_ascii() && i > start {
            out.push(&text[start..i]);
            start = i;
            count = 0;
        }
        count += 1;
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

/// About how long typing `items` takes (ms): key holds (where they apply) + pauses.
pub(crate) fn text_duration_ms(items: &[keys::TextItem], hold_ms: u32, delay_ms: u64) -> u64 {
    let strokes = items.iter().filter(|i| matches!(i, keys::TextItem::Stroke(_))).count() as u64;
    let hold = if TEXT_HOLD_APPLIES { strokes * hold_ms as u64 } else { 0 };
    hold + (items.len() as u64).saturating_sub(1) * delay_ms
}

// ---------------------------------------------------------------------------------------------
// Per-app counters (`status`)

/// Counters of one app, kept here rather than in the hook so every backend has them and they
/// cost no pipe round trip.
#[derive(Debug, Default)]
pub(crate) struct Stats {
    /// Start times of input calls within the last RATE_WINDOW.
    recent: VecDeque<Instant>,
    /// Input calls running or waiting for the app's call lock.
    in_flight: u32,
    clicks: u64,
    clicks_delivered: u64,
}

impl Stats {
    fn started(&mut self, now: Instant) {
        self.prune(now);
        self.recent.push_back(now);
        self.in_flight += 1;
    }

    fn finished(&mut self) {
        self.in_flight = self.in_flight.saturating_sub(1);
    }

    fn clicked(&mut self, delivered: bool) {
        self.clicks += 1;
        self.clicks_delivered += delivered as u64;
    }

    fn prune(&mut self, now: Instant) {
        while self.recent.front().is_some_and(|t| now.saturating_duration_since(*t) >= RATE_WINDOW) {
            self.recent.pop_front();
        }
    }

    /// Input calls per second over the last RATE_WINDOW, one decimal.
    fn per_s(&mut self, now: Instant) -> f64 {
        self.prune(now);
        let r = self.recent.len() as f64 / RATE_WINDOW.as_secs_f64();
        (r * 10.0).round() / 10.0
    }

    /// Calls waiting behind the one that holds the app's call lock.
    fn queue(&self) -> u32 {
        self.in_flight.saturating_sub(1)
    }
}

/// Marks one input call in flight until dropped (also on errors and panics).
struct InFlight<'a> {
    core: &'a Core,
    id: String,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if let Some(s) = lock(&self.core.stats).get_mut(&self.id) {
            s.finished();
        }
    }
}

/// One `status` row. `live` is Err(message) when the backend could not be asked.
fn status_row(
    id: &str,
    pid: u32,
    backend: &str,
    info: &Info,
    live: std::result::Result<&Live, String>,
    stats: &mut Stats,
    now: Instant,
) -> Value {
    let mut row = json!({
        "app_id": id,
        "pid": pid,
        "exe": info.exe,
        "title": info.title,
        "bits": info.bits,
        "backend": backend,
        "owner": null,
        "owner_now": null,
        "actions_per_s": stats.per_s(now),
        "queue": stats.queue(),
        "clicks": stats.clicks,
        "clicks_delivered": stats.clicks_delivered,
        "game_cursor": null,
        "busy": false,
    });
    match live {
        Ok(l) => {
            row["owner"] = json!(l.owner);
            row["owner_now"] = json!(l.owner_now);
            row["game_cursor"] = json!(l.game_cursor.map(|(x, y)| [x, y]));
            row["busy"] = json!(l.busy);
        }
        Err(e) => row["error"] = json!(e),
    }
    row
}

// ---------------------------------------------------------------------------------------------
// Core

pub struct Core {
    /// Platform settings (Windows: `--dll`, `--helper`; Linux: launch serialization).
    pub(crate) cfg: platform::Config,
    pub(crate) apps: Mutex<BTreeMap<String, Arc<App>>>,
    devices: Mutex<DevicePool>,
    /// One lock per app_id, held for a whole input call, so two calls on one app never
    /// interleave their keys or moves.
    gates: Mutex<BTreeMap<String, Arc<Mutex<()>>>>,
    /// Counters per app_id for `status`.
    stats: Mutex<BTreeMap<String, Stats>>,
    /// HTTP port, once `serve` has bound it (none for the MCP door).
    port: OnceLock<u16>,
}

impl Core {
    /// `dll` = `--dll` override (Windows); default is winseat_hook.dll next to winseatd.exe. It
    /// is only resolved when an injection is actually needed. Ignored on Linux.
    pub fn new(dll: Option<PathBuf>) -> Core {
        Core {
            cfg: platform::Config::new(dll),
            apps: Mutex::new(BTreeMap::new()),
            devices: Mutex::new(DevicePool::new()),
            gates: Mutex::new(BTreeMap::new()),
            stats: Mutex::new(BTreeMap::new()),
            port: OnceLock::new(),
        }
    }

    /// Remember the bound HTTP port (reported by `status`).
    pub fn set_port(&self, port: u16) {
        let _ = self.port.set(port);
    }

    /// Set the other-bitness helper (`--helper`, Windows only).
    pub fn with_helper(mut self, helper: Option<PathBuf>) -> Core {
        self.cfg.set_helper(helper);
        self
    }

    /// Forget every app and release what it holds (Windows: held input up, `mode human`; Linux:
    /// kill every seat and its app). Called when winseatd exits, and on drop. A second call
    /// finds nothing left to do.
    pub fn shutdown(&self) {
        let apps: Vec<Arc<App>> = std::mem::take(&mut *lock(&self.apps)).into_values().collect();
        for app in apps {
            app.close();
        }
    }

    /// Run a tool. `args` must be a JSON object (or null = no arguments).
    pub fn call(&self, tool: &str, args: &Value) -> Result<Output> {
        let empty = Map::new();
        let map = match args {
            Value::Null => &empty,
            Value::Object(m) => m,
            _ => bail!("arguments must be a JSON object"),
        };
        let a = Args(map);
        match tool {
            "list_windows" => self.list_windows(&a),
            "attach" => self.attach(&a),
            "launch" => self.launch(&a),
            "view" => self.view(&a),
            "detach" => self.detach(&a),
            "list_apps" => Ok(self.list_apps()),
            "status" => Ok(self.status()),
            "screenshot" => self.screenshot(&a),
            "wait_idle" => self.wait_idle(&a),
            "move" => self.input(tool, &a, |c| {
                let (x, y) = point(c.app, &a, "x", "y")?;
                c.app.move_to(x, y)?;
                Ok(json!({ "x": x, "y": y }))
            }),
            "click" => self.input(tool, &a, |c| self.click(c, &a)),
            "drag" => self.input(tool, &a, |c| self.drag(c, &a)),
            "scroll" => self.input(tool, &a, |c| self.scroll(c.app, &a)),
            "key" => self.input(tool, &a, |c| {
                let combo = keys::parse_combo(a.req_str("keys")?)?;
                press_combo(c, &combo, a.hold(DEFAULT_HOLD_MS)?)?;
                Ok(json!({}))
            }),
            "tap" => self.input(tool, &a, |c| {
                c.app.tap(a.key("key")?, a.hold(DEFAULT_HOLD_MS)?)?;
                Ok(json!({}))
            }),
            "key_down" => self.input(tool, &a, |c| {
                c.app.key_down(a.key("key")?)?;
                Ok(json!({}))
            }),
            "key_up" => self.input(tool, &a, |c| {
                c.app.key_up(a.key("key")?)?;
                Ok(json!({}))
            }),
            "type_text" => self.input(tool, &a, |c| type_text(c, &a)),
            "set_owner" => {
                let app = self.app(&a)?;
                let owner = a.req_str("owner")?;
                Ok(Output::of(app.set_owner(owner)?))
            }
            "state" => Ok(Output::of(self.app(&a)?.state()?)),
            "list_devices" => {
                let kind = parse_kind(a.str("kind")?)?;
                let free_only = a.bool("free_only")?.unwrap_or(false);
                let list = lock(&self.devices).list(Instant::now(), kind, free_only);
                Ok(Output::of(json!({
                    "devices": list,
                    "physical": "not implemented yet (only virtual devices)",
                })))
            }
            "claim_device" => {
                let kind = parse_kind(a.str("kind")?)?;
                let agent = a.str("agent")?.unwrap_or("agent");
                let v = lock(&self.devices).claim(Instant::now(), a.str("device_id")?, kind, agent)?;
                Ok(Output::of(v))
            }
            "release_device" => {
                lock(&self.devices).release(Instant::now(), a.req_str("lease_id")?)?;
                Ok(Output::ok())
            }
            "bind_device" => {
                let app = self.app(&a)?;
                let v = lock(&self.devices).bind(Instant::now(), a.req_str("lease_id")?, app.id())?;
                Ok(Output::of(v))
            }
            "heartbeat" => {
                let v = lock(&self.devices).heartbeat(Instant::now(), a.req_str("lease_id")?)?;
                Ok(Output::of(v))
            }
            other => {
                debug_assert!(!tools::is_tool(other), "tool {other} listed but not handled");
                Err(coded(Code::UnknownTool, format!("unknown tool {other:?}")))
            }
        }
    }

    pub(crate) fn app(&self, a: &Args) -> Result<Arc<App>> {
        let id = a.req_str("app_id")?;
        lock(&self.apps)
            .get(id)
            .cloned()
            .ok_or_else(|| coded(Code::NotFound, format!("unknown app_id {id:?} ({APP_HINT})")))
    }

    /// The call lock of app `id` (created on first use).
    fn gate(&self, id: &str) -> Arc<Mutex<()>> {
        lock(&self.gates).entry(id.to_string()).or_default().clone()
    }

    /// Common part of every input tool: find the app, check the optional device_id, wait for
    /// any other input call on the same app to finish (one call at a time per app), refuse
    /// while the human owns the app (unless `force: true`; `key_up` is never refused so held
    /// keys can always be released), run `f`. Long tools re-check the owner between steps
    /// (`Call::check`) and stop with `refused` when the human takes over mid-call.
    fn input(&self, tool: &str, a: &Args, f: impl FnOnce(&Call) -> Result<Value>) -> Result<Output> {
        let app = self.app(a)?;
        if let Some(dev) = a.str("device_id")? {
            lock(&self.devices).check_input_device(Instant::now(), app.id(), dev)?;
        }
        let force = a.bool("force")?.unwrap_or(false);
        // Counted before waiting for the call lock, so `queue` sees the calls that wait.
        lock(&self.stats).entry(app.id().to_string()).or_default().started(Instant::now());
        let _in_flight = InFlight { core: self, id: app.id().to_string() };
        let gate = self.gate(app.id());
        let _one_call_at_a_time = lock(&gate);
        let call = Call { app: &app, tool, unchecked: force || tool == "key_up" };
        call.check(json!({}))?;
        Ok(Output::of(f(&call)?))
    }

    /// `detach {app_id, close?}`. `close: true` also ends the app, but only one winseatd
    /// started with `launch` (checked before anything is released: a refused call changes
    /// nothing).
    fn detach(&self, a: &Args) -> Result<Output> {
        let id = a.req_str("app_id")?;
        let close = a.bool("close")?.unwrap_or(false);
        let app = {
            let mut apps = lock(&self.apps);
            let Some(app) = apps.get(id).cloned() else {
                return Err(coded(Code::NotFound, format!("unknown app_id {id:?}")));
            };
            if close && !app.launched() {
                return Err(coded(Code::BadRequest, "close only works for apps started with launch"));
            }
            apps.remove(id);
            app
        };
        lock(&self.gates).remove(id);
        lock(&self.stats).remove(id);
        lock(&self.devices).unbind_app(id);
        let extra = app.close();
        let ended = close.then(|| app.terminate());
        eprintln!("winseatd: detach {id}{}", if close { " close=true" } else { "" });
        let mut out = Map::new();
        out.insert("app_id".into(), json!(id));
        for v in [Some(extra), ended].into_iter().flatten() {
            if let Value::Object(m) = v {
                out.extend(m);
            }
        }
        if close {
            // The backends' note says the app keeps running, which is wrong after a close.
            out.remove("note");
        }
        Ok(Output { data: out, image: None })
    }

    fn list_apps(&self) -> Output {
        let apps: Vec<Value> = lock(&self.apps)
            .values()
            .map(|app| json!({ "app_id": app.id(), "pid": app.pid(), "backend": app.backend() }))
            .collect();
        Output::of(json!({ "apps": apps }))
    }

    /// `status`: every app with its owner, counters and game cursor, the device pool and the
    /// daemon. One `state` (+ `gcursor`) round trip per hook app; an app whose pipe is busy
    /// reports its last known owner with `busy: true` instead of waiting.
    fn status(&self) -> Output {
        let apps: Vec<Arc<App>> = lock(&self.apps).values().cloned().collect();
        let rows: Vec<Value> = apps
            .iter()
            .map(|app| {
                // Asked without holding any registry lock: the backend may take a moment.
                let live = app.live().map_err(|e| format!("{e:#}"));
                let info = app.info();
                let mut stats = lock(&self.stats);
                let s = stats.entry(app.id().to_string()).or_default();
                status_row(app.id(), app.pid(), app.backend(), &info, live.as_ref().map_err(Clone::clone), s, Instant::now())
            })
            .collect();
        let (mice, keyboards) = {
            let d = lock(&self.devices);
            (d.count(Kind::Mouse), d.count(Kind::Keyboard))
        };
        Output::of(json!({
            "apps": rows,
            "devices": { "mice": mice, "keyboards": keyboards },
            "daemon": { "port": self.port.get(), "pid": std::process::id(), "version": env!("CARGO_PKG_VERSION") },
        }))
    }

    /// Count one click on `id` (and whether the app is known to have read it).
    fn count_click(&self, id: &str, delivered: bool) {
        lock(&self.stats).entry(id.to_string()).or_default().clicked(delivered);
    }

    fn screenshot(&self, a: &Args) -> Result<Output> {
        let app = self.app(a)?;
        match a.str("format")?.unwrap_or("png") {
            "png" => {}
            "jpeg" | "jpg" => return Err(coded(Code::Unsupported, "format jpeg is not supported yet (use png)")),
            f => bail!("unknown format {f:?}"),
        }
        if a.bool("grid")?.unwrap_or(false) {
            return Err(coded(Code::Unsupported, "grid overlay is not supported yet"));
        }
        let max_side = match a.u64("max_side")? {
            None => 0,
            Some(v) if v >= 16 => v.min(u32::MAX as u64) as u32,
            Some(v) => bail!("max_side {v} is too small (min 16)"),
        };
        let img = app.capture()?;
        let (cw, ch) = (img.width, img.height);
        let (img, scale) = capture::downscale(img, max_side);
        let png = capture::encode_png(&img).code(Code::Internal)?;
        let mut out = Output::of(json!({
            "app_id": app.id(),
            "width": img.width,
            "height": img.height,
            "scale": scale,
            "client_width": cw,
            "client_height": ch,
            "format": "png",
        }));
        out.image = Some(Image {
            mime: "image/png",
            base64: base64::engine::general_purpose::STANDARD.encode(&png),
        });
        Ok(out)
    }

    fn click(&self, c: &Call, a: &Args) -> Result<Value> {
        let app = c.app;
        let button = a.button()?;
        let hold_ms = a.hold(DEFAULT_HOLD_MS)?;
        let double = a.bool("double")?.unwrap_or(false);
        if double && 2 * hold_ms as u64 > MAX_CALL_MS {
            bail!("a double click with hold_ms {hold_ms} would take over {} s (max {} s)", MAX_CALL_MS / 1000, MAX_CALL_MS / 1000);
        }
        let pos = move_if_given(app, a)?;
        self.count_click(app.id(), app.click_delivered(button, hold_ms)?);
        if double {
            std::thread::sleep(Duration::from_millis(60));
            c.check(json!({ "clicks": 1 }))?;
            self.count_click(app.id(), app.click_delivered(button, hold_ms)?);
        }
        Ok(match pos {
            Some((x, y)) => json!({ "x": x, "y": y }),
            None => json!({}),
        })
    }

    fn drag(&self, c: &Call, a: &Args) -> Result<Value> {
        let app = c.app;
        let button = a.button()?;
        let (x1, y1) = point(app, a, "x1", "y1")?;
        let (x2, y2) = point(app, a, "x2", "y2")?;
        let steps = a.i64("steps")?.unwrap_or(10).clamp(1, 100) as i32;
        app.move_to(x1, y1)?;
        std::thread::sleep(SETTLE);
        c.check(json!({ "from": [x1, y1], "steps_done": 0 }))?;
        app.button(button, true)?;
        let moved = (|| -> Result<()> {
            std::thread::sleep(Duration::from_millis(80));
            for i in 1..=steps {
                c.check(json!({ "from": [x1, y1], "steps_done": i - 1 }))?;
                let x = x1 + (x2 - x1) * i / steps;
                let y = y1 + (y2 - y1) * i / steps;
                app.move_to(x, y)?;
                std::thread::sleep(Duration::from_millis(20));
            }
            std::thread::sleep(Duration::from_millis(80));
            Ok(())
        })();
        // Always release, even when a move failed.
        let up = app.button(button, false);
        moved?;
        up?;
        Ok(json!({ "from": [x1, y1], "to": [x2, y2] }))
    }

    /// Move to x,y (if given), then scroll `amount` notches (positive = up/away, or right when
    /// horizontal).
    fn scroll(&self, app: &App, a: &Args) -> Result<Value> {
        let amount = a.i64("amount")?.ok_or_else(|| anyhow!("missing amount"))?;
        let horizontal = a.bool("horizontal")?.unwrap_or(false);
        let delta = wheel_delta(amount)?;
        let pos = move_if_given(app, a)?;
        app.wheel(amount, horizontal)?;
        let mut out = json!({ "amount": amount, "delta": delta, "horizontal": horizontal });
        if let Some((x, y)) = pos {
            out["x"] = json!(x);
            out["y"] = json!(y);
        }
        Ok(out)
    }

    /// Poll every 100 ms: fingerprint of a 64-px thumbnail + the owner. Ok once the picture has
    /// not changed for `quiet_ms` AND the agent owns the app; `timeout` otherwise.
    fn wait_idle(&self, a: &Args) -> Result<Output> {
        let app = self.app(a)?;
        let timeout_ms = match a.u64("timeout_ms")? {
            None => IDLE_DEFAULT_TIMEOUT_MS,
            Some(v) if v <= IDLE_MAX_TIMEOUT_MS => v,
            Some(v) => bail!("timeout_ms {v} is too long (max {IDLE_MAX_TIMEOUT_MS})"),
        };
        let quiet_ms = match a.u64("quiet_ms")? {
            None => IDLE_DEFAULT_QUIET_MS,
            Some(v) if v <= IDLE_MAX_TIMEOUT_MS => v,
            Some(v) => bail!("quiet_ms {v} is too long (max {IDLE_MAX_TIMEOUT_MS})"),
        };
        let quiet = Duration::from_millis(quiet_ms);
        let start = Instant::now();
        let deadline = start + Duration::from_millis(timeout_ms);
        let mut last: Option<u64> = None;
        let mut stable_since = start;
        let mut changes = 0u32;
        loop {
            let own = app.ownership()?;
            let img = app.capture()?;
            let (thumb, _) = capture::downscale(img, IDLE_THUMB_SIDE);
            let fp = capture::fingerprint(&thumb);
            let now = Instant::now();
            if last != Some(fp) {
                if last.is_some() {
                    changes += 1;
                }
                last = Some(fp);
                stable_since = now;
            }
            let still_for = now.duration_since(stable_since);
            let waited = now.duration_since(start).as_millis() as u64;
            if still_for >= quiet && !own.human {
                return Ok(Output::of(json!({
                    "app_id": app.id(),
                    "owner": own.owner,
                    "waited_ms": waited,
                    "quiet_ms": quiet_ms,
                    "changes": changes,
                })));
            }
            if now >= deadline {
                let why = if own.human { "the human owns it" } else { "the window is still changing" };
                return Err(coded_with(
                    Code::Timeout,
                    format!("{} did not become idle within {timeout_ms} ms ({why}; owner={})", app.id(), own.owner),
                    json!({ "owner": own.owner, "waited_ms": waited, "still_ms": still_for.as_millis() as u64 }),
                ));
            }
            std::thread::sleep(IDLE_POLL.min(deadline.saturating_duration_since(now)).max(Duration::from_millis(1)));
        }
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn parse_kind(s: Option<&str>) -> Result<Option<Kind>> {
    match s {
        None => Ok(None),
        Some(k) => Kind::parse(k).map(Some).ok_or_else(|| anyhow!("bad kind {k:?} (mouse, keyboard)")),
    }
}

/// `scroll` amount (notches, non-zero, at most MAX_SCROLL either way) → wheel delta.
pub(crate) fn wheel_delta(amount: i64) -> Result<i32> {
    if amount == 0 {
        bail!("amount must not be 0 (notches; positive = up/away, negative = down/towards you)");
    }
    if !(-MAX_SCROLL..=MAX_SCROLL).contains(&amount) {
        bail!("amount {amount} is out of range (-{MAX_SCROLL}..{MAX_SCROLL} notches)");
    }
    Ok((amount * WHEEL_DELTA) as i32)
}

/// `type_text {text, hold_ms?, delay_ms?}`: at most MAX_TEXT characters and MAX_CALL_MS of key
/// holds + pauses. Sent in pieces (TEXT_CHUNK); the owner is checked before each piece.
fn type_text(c: &Call, a: &Args) -> Result<Value> {
    let text = a.req_str("text")?;
    if text.chars().count() > MAX_TEXT {
        bail!("text is longer than {MAX_TEXT} characters");
    }
    let hold_ms = a.hold(DEFAULT_HOLD_MS)?;
    let delay_ms = match a.u64("delay_ms")? {
        None => 0,
        Some(v) if v <= MAX_TEXT_DELAY_MS => v,
        Some(v) => bail!("delay_ms {v} is too long (max {MAX_TEXT_DELAY_MS})"),
    };
    let items = keys::text_to_items(text)?;
    let total = text_duration_ms(&items, hold_ms, delay_ms);
    if total > MAX_CALL_MS {
        bail!(
            "type_text would take about {} s (max {} s per call); lower hold_ms / delay_ms or split the text",
            total.div_ceil(1000),
            MAX_CALL_MS / 1000
        );
    }
    let delay = Duration::from_millis(delay_ms);
    let mut done = [0u64; 3];
    const FIELDS: [&str; 3] = ["typed", "keys", "chars"];
    for (i, piece) in text_chunks(text, TEXT_CHUNK).into_iter().enumerate() {
        if i > 0 {
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }
            c.check(json!({ "typed": done[0] }))?;
        }
        let v = c.app.type_text(piece, hold_ms, delay)?;
        for (n, k) in done.iter_mut().zip(FIELDS) {
            *n += v.get(k).and_then(Value::as_u64).unwrap_or(0);
        }
    }
    Ok(json!({ "typed": done[0], "keys": done[1], "chars": done[2] }))
}

/// `key` combo: modifiers down, last key tapped, modifiers up in reverse (always released).
/// Where the human can take the app over, the owner is checked before each key goes down.
fn press_combo(c: &Call, keys: &[Key], hold_ms: u32) -> Result<()> {
    if !OWNER_CAN_CHANGE || c.unchecked {
        return c.app.combo(keys, hold_ms);
    }
    let (last, mods) = keys.split_last().ok_or_else(|| anyhow!("empty key combo"))?;
    let mut down: Vec<Key> = Vec::new();
    let r = (|| -> Result<()> {
        for m in mods {
            if !down.is_empty() {
                c.check(json!({ "keys_down": down.len() }))?;
            }
            c.app.key_down(*m)?;
            down.push(*m);
        }
        if !down.is_empty() {
            c.check(json!({ "keys_down": down.len() }))?;
        }
        c.app.tap(*last, hold_ms)
    })();
    let mut release_err = None;
    for m in down.iter().rev() {
        if let Err(e) = c.app.key_up(*m) {
            if release_err.is_none() {
                release_err = Some(e);
            }
        }
    }
    r?;
    release_err.map_or(Ok(()), Err)
}

/// `{typed, keys, chars}` for a `type_text` reply: items typed, how many were key strokes and
/// how many were sent as characters.
pub(crate) fn typed_counts(items: &[keys::TextItem]) -> Value {
    let chars = items.iter().filter(|i| matches!(i, keys::TextItem::Char(_))).count();
    json!({ "typed": items.len(), "keys": items.len() - chars, "chars": chars })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_conversion() {
        assert_eq!(grid_to_px(0.0, 640), 0);
        assert_eq!(grid_to_px(500.0, 640), 320);
        assert_eq!(grid_to_px(1000.0, 640), 639);
        assert_eq!(grid_to_px(999.9, 640), 639);
        assert_eq!(grid_to_px(250.0, 480), 120);
        assert_eq!(grid_to_px(-5.0, 480), 0);
        assert_eq!(grid_to_px(500.0, 0), 0);
        assert_eq!(to_px(Space::Grid, 500.0, 1000.0, (800, 600)).unwrap(), (400, 599));
        assert!(to_px(Space::Grid, 1001.0, 0.0, (800, 600)).is_err());
        assert!(to_px(Space::Grid, 10.0, 10.0, (0, 600)).is_err());
        assert_eq!(to_px(Space::Px, 10.4, -3.6, (0, 0)).unwrap(), (10, -4));
        assert!(to_px(Space::Px, f64::NAN, 0.0, (0, 0)).is_err());
    }

    #[test]
    fn scroll_amounts() {
        assert_eq!(wheel_delta(1).unwrap(), 120);
        assert_eq!(wheel_delta(-3).unwrap(), -360);
        assert_eq!(wheel_delta(MAX_SCROLL).unwrap(), 12_000);
        assert_eq!(wheel_delta(-MAX_SCROLL).unwrap(), -12_000);
        assert!(wheel_delta(0).is_err());
        assert!(wheel_delta(MAX_SCROLL + 1).is_err());
        assert!(wheel_delta(i64::MIN).is_err());
        assert!(i16::try_from(wheel_delta(MAX_SCROLL).unwrap()).is_ok());
    }

    #[test]
    fn space_parse() {
        assert_eq!(Space::parse(None).unwrap(), Space::Px);
        assert_eq!(Space::parse(Some("GRID")).unwrap(), Space::Grid);
        assert!(Space::parse(Some("pt")).is_err());
    }

    #[test]
    fn typed_count_shape() {
        let items = keys::text_to_items("ab שלום").unwrap();
        let v = typed_counts(&items);
        assert_eq!((v["typed"].as_u64(), v["keys"].as_u64(), v["chars"].as_u64()), (Some(7), Some(3), Some(4)));
    }

    #[test]
    fn text_pieces() {
        let t = "ab שלום! e\u{301}x 👍🏽";
        for max in [1, 2, 5, MAX_TEXT] {
            let p = text_chunks(t, max);
            assert_eq!(p.concat(), t, "max {max}");
            assert!(p.iter().all(|s| !s.is_empty()));
            // Never cut before a non-ASCII character (keeps marks and emoji modifiers attached).
            for s in &p[1..] {
                assert!(s.chars().next().unwrap().is_ascii(), "{p:?}");
            }
        }
        assert_eq!(text_chunks("abc", 1), vec!["a", "b", "c"]);
        assert_eq!(text_chunks("aשלום", 1), vec!["aשלום"]);
        assert_eq!(text_chunks("abc", MAX_TEXT), vec!["abc"]);
        assert!(text_chunks("", 1).is_empty());
    }

    #[test]
    fn text_duration_cap() {
        let items = keys::text_to_items(&"a".repeat(MAX_TEXT)).unwrap();
        let hold = if TEXT_HOLD_APPLIES { MAX_TEXT as u64 * 120 } else { 0 };
        assert_eq!(text_duration_ms(&items, 120, 0), hold);
        assert_eq!(text_duration_ms(&items, 0, 10), (MAX_TEXT as u64 - 1) * 10);
        assert_eq!(text_duration_ms(&[], 120, 10), 0);
        let core = Core::new(None);
        // Validation of a too-long call happens once an app exists; without one: not_found.
        let e = core.call("type_text", &json!({"app_id": "app-1", "text": "x", "delay_ms": 1000})).unwrap_err();
        assert_eq!(crate::error::code_of(&e), Code::NotFound);
    }

    #[test]
    fn error_codes_of_tools() {
        use crate::error::code_of;
        let core = Core::new(None);
        let code = |tool: &str, args: Value| code_of(&core.call(tool, &args).unwrap_err());
        assert_eq!(code("move", json!({"app_id": "app-1", "x": 1, "y": 2})), Code::NotFound);
        assert_eq!(code("wait_idle", json!({"app_id": "app-1"})), Code::NotFound);
        assert_eq!(code("detach", json!({"app_id": "app-1"})), Code::NotFound);
        assert_eq!(code("detach", json!({"app_id": "app-1", "close": true})), Code::NotFound);
        assert_eq!(code("detach", json!({"app_id": "app-1", "close": "yes"})), Code::BadRequest);
        assert_eq!(code("view", json!({"app_id": "app-1"})), if cfg!(target_os = "linux") { Code::NotFound } else { Code::Unsupported });
        assert_eq!(code("move", json!({"app_id": 5})), Code::BadRequest);
        assert_eq!(code("frobnicate", json!({})), Code::UnknownTool);
        assert_eq!(code("release_device", json!({"lease_id": "x"})), Code::BadRequest);
    }

    #[test]
    fn counters() {
        let t0 = Instant::now();
        let mut s = Stats::default();
        assert_eq!((s.per_s(t0), s.queue()), (0.0, 0));
        // 7 calls in the window: 1.4/s; three still in flight: two wait behind the first.
        for i in 0..7 {
            s.started(t0 + Duration::from_millis(i * 100));
        }
        for _ in 0..4 {
            s.finished();
        }
        assert_eq!(s.per_s(t0 + Duration::from_secs(1)), 1.4);
        assert_eq!(s.queue(), 2);
        // Calls older than the window drop out (the first at t0+0.0 .. t0+0.6 s).
        assert_eq!(s.per_s(t0 + RATE_WINDOW + Duration::from_millis(350)), 0.6);
        assert_eq!(s.per_s(t0 + RATE_WINDOW + Duration::from_secs(1)), 0.0);
        s.finished();
        s.finished();
        s.finished();
        s.finished();
        assert_eq!(s.queue(), 0, "never below zero");
        s.clicked(true);
        s.clicked(false);
        s.clicked(crate::backend::says_delivered(Some("delivered")));
        assert_eq!((s.clicks, s.clicks_delivered), (3, 2));
    }

    #[test]
    fn status_shape() {
        let core = Core::new(None);
        core.set_port(47811);
        let v = Value::Object(core.call("status", &Value::Null).unwrap().data);
        assert!(v["apps"].as_array().unwrap().is_empty());
        assert_eq!(v["devices"], json!({ "mice": 1, "keyboards": 1 }));
        assert_eq!(v["daemon"]["port"], 47811);
        assert_eq!(v["daemon"]["pid"], std::process::id());
        assert_eq!(v["daemon"]["version"], env!("CARGO_PKG_VERSION"));
        assert!(Core::new(None).call("status", &Value::Null).unwrap().data["daemon"]["port"].is_null());
        // A claim adds a virtual mouse when the free one is taken.
        core.call("claim_device", &json!({"kind": "mouse"})).unwrap();
        core.call("claim_device", &json!({"kind": "mouse"})).unwrap();
        assert_eq!(core.call("status", &Value::Null).unwrap().data["devices"]["mice"], 2);

        let t0 = Instant::now();
        let mut s = Stats::default();
        s.started(t0);
        s.clicked(true);
        let info = Info { exe: Some("game.exe".into()), title: Some("משחק — Game".into()), bits: Some(32) };
        let live = Live { owner: "auto", owner_now: "human", game_cursor: Some((320, 240)), busy: false };
        let row = status_row("app-7", 7, "hook", &info, Ok(&live), &mut s, t0);
        let keys: Vec<&str> = row.as_object().unwrap().keys().map(String::as_str).collect();
        for k in [
            "app_id", "pid", "exe", "title", "bits", "backend", "owner", "owner_now", "actions_per_s", "queue",
            "clicks", "clicks_delivered", "game_cursor", "busy",
        ] {
            assert!(keys.contains(&k), "missing {k}: {row}");
        }
        assert_eq!(row["owner"], "auto");
        assert_eq!(row["owner_now"], "human");
        assert_eq!(row["game_cursor"], json!([320, 240]));
        assert_eq!(row["title"], "משחק — Game");
        assert_eq!((row["actions_per_s"].as_f64(), row["queue"].as_u64()), (Some(0.2), Some(0)));
        assert_eq!((row["clicks"].as_u64(), row["clicks_delivered"].as_u64()), (Some(1), Some(1)));
        let row = status_row("app-7", 7, "hook", &Info::default(), Err("pipe broke".into()), &mut s, t0);
        assert!(row["owner"].is_null() && row["game_cursor"].is_null() && row["exe"].is_null());
        assert_eq!(row["error"], "pipe broke");
    }

    #[test]
    fn tools_without_apps() {
        let core = Core::new(None);
        assert!(core.call("scroll", &json!({"app_id": "app-1", "amount": 3})).unwrap_err().to_string().contains("unknown app_id"));
        assert!(core.call("type_text", &json!({"app_id": "app-1", "text": "שלום"})).unwrap_err().to_string().contains("unknown app_id"));
        assert!(core.call("move", &json!({"app_id": "app-1", "x": 1, "y": 2})).unwrap_err().to_string().contains("unknown app_id"));
        assert!(core.call("state", &json!([1])).is_err());
        let d = core.call("list_devices", &Value::Null).unwrap();
        assert_eq!(d.data["devices"].as_array().unwrap().len(), 2);
        let c = core.call("claim_device", &json!({"kind": "mouse", "agent": "t"})).unwrap();
        let lease = c.data["lease_id"].as_str().unwrap().to_string();
        assert!(core.call("heartbeat", &json!({"lease_id": lease})).is_ok());
        assert!(core.call("bind_device", &json!({"lease_id": lease, "app_id": "app-9"})).is_err());
        assert!(core.call("release_device", &json!({"lease_id": lease})).is_ok());
        core.shutdown();
        assert!(core.call("list_apps", &Value::Null).unwrap().data["apps"].as_array().unwrap().is_empty());
    }
}
