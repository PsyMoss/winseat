//! One launched app in its own headless sway (own seat, cursor, keyboard, focus); the owner's
//! desktop is never touched. Pointer: `wayland.rs`; keyboard: `wtype` (`key_down` keeps a
//! holder `wtype` running until `key_up`); picture: `grim`; X11 apps: sway's Xwayland.

use std::collections::BTreeMap;
use std::fs::File;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use winseat_proto::{Button, Key};

use super::keysym::{self, Segment};
use super::util::{self, View};
use super::wayland::{self, VPointer};
use crate::backend::{AppOps, Ownership};
use crate::capture::{self, RgbImage};
use crate::error::{Code, CodeExt, coded};
use crate::keys;
use crate::registry::{lock, typed_counts};

pub const DEFAULT_WIDTH: u32 = 1280;
pub const DEFAULT_HEIGHT: u32 = 800;
const MIN_SIDE: u64 = 64;
const MAX_SIDE: u64 = 8192;
const MAX_ARGS: usize = 1024;
/// Environment names `launch` refuses in `env`: they would point the app at another display
/// (e.g. the owner's desktop) or another compositor.
pub const RESERVED_ENV: &[&str] = &[
    "WAYLAND_DISPLAY",
    "WAYLAND_SOCKET",
    "DISPLAY",
    "XDG_RUNTIME_DIR",
    "SWAYSOCK",
    "I3SOCK",
    "XAUTHORITY",
    "DBUS_SESSION_BUS_ADDRESS",
];

const SWAY_START_TIMEOUT: Duration = Duration::from_secs(10);
const WINDOW_TIMEOUT: Duration = Duration::from_secs(10);
const DISPLAY_TIMEOUT: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(50);
/// Minimum pause between two `wtype` runs on one seat.
const WTYPE_GAP: Duration = Duration::from_millis(80);
/// `key_down` holds the key at most this long (the holder `wtype` then exits).
const HOLD_FOREVER_MS: u32 = 3_600_000;
/// Pause at the start of every `wtype` run: the app must see the new virtual keyboard (and its
/// keymap) before the first key, or it drops that key (seen with Chrome and foot).
const WTYPE_PRIME_MS: &str = "60";
/// Time for a holder `wtype` to connect and press before key_down returns.
const HOLD_SETTLE: Duration = Duration::from_millis(150);
const LOG_TAIL: usize = 1500;

static SEAT_COUNTER: AtomicU32 = AtomicU32::new(1);

/// Validated `launch` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub argv: Vec<String>,
    pub width: u32,
    pub height: u32,
    pub env: Vec<(String, String)>,
}

fn side(v: Option<u64>, default: u32, what: &str) -> Result<u32> {
    match v {
        None => Ok(default),
        Some(v) if (MIN_SIDE..=MAX_SIDE).contains(&v) => Ok(v as u32),
        Some(v) => bail!("{what} {v} is out of range ({MIN_SIDE}..{MAX_SIDE})"),
    }
}

/// Is `k` a valid environment variable name ([A-Za-z_][A-Za-z0-9_]*)?
fn env_name_ok(k: &str) -> bool {
    let mut b = k.bytes();
    b.next().is_some_and(|c| c.is_ascii_alphabetic() || c == b'_') && b.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// Check `launch` arguments: `command` = non-empty argv array of strings, `width`/`height`
/// 64..8192 (default 1280x800), `env` = object of string values with plain names, none of
/// [`RESERVED_ENV`]. No shell is involved anywhere: argv goes to execve as is.
pub fn parse_launch(command: Option<&Value>, width: Option<u64>, height: Option<u64>, env: Option<&Value>) -> Result<LaunchSpec> {
    let arr = match command {
        None => bail!("missing command (an argv array, e.g. [\"foot\"])"),
        Some(Value::Array(a)) => a,
        Some(_) => bail!("command must be an array of strings (argv, e.g. [\"foot\", \"-e\", \"htop\"]); no shell is used"),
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
        bail!("command[0] (the program) must not be empty");
    }
    let width = side(width, DEFAULT_WIDTH, "width")?;
    let height = side(height, DEFAULT_HEIGHT, "height")?;
    let mut vars = Vec::new();
    match env {
        None => {}
        Some(Value::Object(m)) => {
            for (k, v) in m {
                if !env_name_ok(k) {
                    bail!("env: bad variable name {k:?}");
                }
                if RESERVED_ENV.contains(&k.as_str()) {
                    bail!("env: {k} is set by winseatd (the app must stay on its own seat)");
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
    Ok(LaunchSpec { argv, width, height, env: vars })
}

/// sway config of a seat: one output of the requested size, no borders (the single tiled window
/// fills the output without being put in fullscreen, so browsers keep their toolbars), cursor
/// never hidden, Xwayland on demand.
pub fn sway_config(width: u32, height: u32) -> String {
    format!(
        "output HEADLESS-1 resolution {width}x{height} position 0 0\n\
         default_border none\n\
         default_floating_border none\n\
         seat * hide_cursor 0\n\
         focus_follows_mouse no\n\
         xwayland enable\n"
    )
}

/// Child processes of a seat. Dropping it kills them all and removes the seat's temp dir.
#[derive(Default)]
struct Procs {
    sway: Option<Child>,
    app: Option<Child>,
    vnc: Option<(Child, u16)>,
    /// key_down holders by keysym.
    held: BTreeMap<&'static str, Child>,
    dir: Option<PathBuf>,
}

/// SIGTERM to the process group `pid` leads (children are started with process_group(0)).
fn term_group(pid: u32) {
    if let Ok(p) = libc::pid_t::try_from(pid) {
        if p > 0 {
            // SAFETY: plain kill(2) on a negative pid = that process group.
            unsafe { libc::kill(-p, libc::SIGTERM) };
        }
    }
}

/// SIGKILL `c` and reap it.
fn kill_reap(mut c: Child) {
    let _ = c.kill();
    let _ = c.wait();
}

/// Wait up to `grace` for `c` to exit, then SIGKILL it; always reaps it.
fn stop(c: &mut Child, grace: Duration) {
    let end = Instant::now() + grace;
    while Instant::now() < end {
        match c.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    let _ = c.kill();
    let _ = c.wait();
}

impl Procs {
    fn kill_all(&mut self) {
        for (_, c) in std::mem::take(&mut self.held) {
            kill_reap(c);
        }
        if let Some((c, _)) = self.vnc.take() {
            kill_reap(c);
        }
        for (c, grace) in [(self.app.take(), Duration::from_secs(1)), (self.sway.take(), Duration::from_secs(2))] {
            if let Some(mut c) = c {
                // Only while the leader is unreaped: after wait() its pid (= the group id) may
                // belong to someone else.
                if matches!(c.try_wait(), Ok(None)) {
                    term_group(c.id());
                }
                stop(&mut c, grace);
            }
        }
        if let Some(d) = self.dir.take() {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    fn running(c: &mut Option<Child>) -> bool {
        c.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }
}

impl Drop for Procs {
    fn drop(&mut self) {
        self.kill_all();
    }
}

/// Ask the kernel to SIGTERM the child when the thread that spawned it dies (winseatd's HTTP
/// workers and the MCP main thread live as long as winseatd), so a killed winseatd does not
/// leave seats behind.
fn die_with_parent(cmd: &mut Command) {
    let hook = || -> std::io::Result<()> {
        // SAFETY: prctl is async-signal-safe; nothing else runs between fork and exec here.
        unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as libc::c_ulong) };
        Ok(())
    };
    // SAFETY: the hook only calls prctl (see above).
    unsafe { cmd.pre_exec(hook) };
}

/// The user's runtime dir: `$XDG_RUNTIME_DIR`, else `/run/user/<uid>`.
fn runtime_dir() -> Result<PathBuf> {
    if let Some(d) = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map(PathBuf::from) {
        if d.is_dir() {
            return Ok(d);
        }
    }
    let uid = uid();
    let d = PathBuf::from(format!("/run/user/{uid}"));
    if d.is_dir() {
        return Ok(d);
    }
    Err(coded(Code::Unsupported, "no XDG_RUNTIME_DIR (and no /run/user/<uid>); a seat needs one for its Wayland socket"))
}

/// Can `prog` be started (a path that exists, or a name found on PATH)? Checked before wrapping
/// the app in dbus-run-session, which would otherwise hide a missing program.
fn program_exists(prog: &str) -> bool {
    if prog.contains('/') { Path::new(prog).is_file() } else { util::which(prog).is_some() }
}

fn uid() -> u32 {
    // SAFETY: getuid cannot fail.
    unsafe { libc::getuid() }
}

fn log_file(path: &Path) -> Result<(Stdio, Stdio)> {
    let f = File::create(path).with_context(|| format!("cannot create {}", path.display()))?;
    let g = f.try_clone()?;
    Ok((Stdio::from(f), Stdio::from(g)))
}

fn swaymsg(ipc: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = Command::new("swaymsg")
        .arg("-s")
        .arg(ipc)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("cannot run swaymsg")?;
    if !out.status.success() {
        let mut msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if msg.is_empty() {
            msg = String::from_utf8_lossy(&out.stdout).trim().to_string();
        }
        bail!("swaymsg {} failed ({}): {msg}", args.join(" "), out.status);
    }
    Ok(out.stdout)
}

fn get_tree(ipc: &Path) -> Result<Value> {
    let raw = swaymsg(ipc, &["-r", "-t", "get_tree"])?;
    serde_json::from_slice(&raw).context("swaymsg get_tree: bad JSON")
}

pub struct Seat {
    pub id: String,
    /// The app's pid (our child).
    pub pid: u32,
    sway_pid: u32,
    command: Vec<String>,
    dir: PathBuf,
    runtime_dir: PathBuf,
    wayland_display: String,
    x_display: Option<String>,
    ipc: PathBuf,
    /// The app runs under `dbus-run-session` (its own D-Bus session bus).
    dbus_session: bool,
    size: (u32, u32),
    procs: Mutex<Procs>,
    pointer: Mutex<VPointer>,
    /// Last pointer position (None until the first move) and held buttons (bit per Button).
    cursor: Mutex<(Option<(i32, i32)>, u8)>,
    /// When the last `wtype` run ended (see `wtype`).
    last_wtype: Mutex<Option<Instant>>,
}

impl Seat {
    /// Start a headless sway, then the app on it; wait up to 10 s for its window.
    /// Returns the seat and the first window (None if the app shows none within 10 s).
    pub fn launch(spec: &LaunchSpec) -> Result<(Seat, Option<View>)> {
        let runtime_dir = runtime_dir()?;
        let n = SEAT_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("winseat-seat-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        crate::startup::create_private_dir(&dir)?;
        // From here on, an early return drops `procs`, which kills what was started and
        // removes the temp dir.
        let mut procs = Procs::default();
        procs.dir = Some(dir.clone());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        let config = dir.join("sway.conf");
        std::fs::write(&config, sway_config(spec.width, spec.height))?;

        // --- sway
        let (out, err) = log_file(&dir.join("sway.log"))?;
        let mut cmd = Command::new("sway");
        cmd.arg("-c")
            .arg(&config)
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY")
            .env_remove("SWAYSOCK")
            .env_remove("I3SOCK")
            .env("XDG_RUNTIME_DIR", &runtime_dir)
            .env("WLR_BACKENDS", "headless")
            .env("WLR_LIBINPUT_NO_DEVICES", "1")
            .env("WLR_RENDERER", "pixman")
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .process_group(0);
        die_with_parent(&mut cmd);
        let sway = cmd.spawn().map_err(|e| coded(Code::Unsupported, format!("cannot start sway: {e}")))?;
        let sway_pid = sway.id();
        procs.sway = Some(sway);
        let ipc = runtime_dir.join(format!("sway-ipc.{}.{sway_pid}.sock", uid()));
        let sway_log = dir.join("sway.log");
        let deadline = Instant::now() + SWAY_START_TIMEOUT;
        let sway_failed = |why: String| coded(Code::Internal, format!("{why}: {}", util::log_tail(&sway_log, LOG_TAIL)));
        loop {
            if let Some(Ok(Some(st))) = procs.sway.as_mut().map(|c| c.try_wait()) {
                return Err(sway_failed(format!("sway exited at startup ({st})")));
            }
            if ipc.exists() && swaymsg(&ipc, &["-t", "get_version"]).is_ok() {
                break;
            }
            if Instant::now() >= deadline {
                return Err(sway_failed("sway did not come up within 10 s".into()));
            }
            std::thread::sleep(POLL);
        }

        // --- its Wayland socket: ask this sway over its own IPC (it sets WAYLAND_DISPLAY for
        // what it execs), so other compositors starting at the same time cannot confuse us.
        let wayland_display = sway_env(&ipc, &dir, "WAYLAND_DISPLAY")
            .filter(|d| !d.is_empty() && !d.contains('/'))
            .ok_or_else(|| sway_failed("sway did not tell its WAYLAND_DISPLAY within 3 s".into()))?;
        let socket = runtime_dir.join(&wayland_display);
        if !socket.exists() {
            return Err(sway_failed(format!("sway's Wayland socket {} does not exist", socket.display())));
        }

        // --- DISPLAY for X11 apps: same way.
        let x_display = if util::which("Xwayland").is_some() { sway_env(&ipc, &dir, "DISPLAY") } else { None };

        // --- pointer before the app, so the seat has a pointer when the app binds it.
        let pointer = VPointer::connect(&socket, spec.width, spec.height)
            .map_err(|e| coded(Code::Internal, format!("virtual pointer on {wayland_display}: {e:#}")))?;

        // --- the app: our own child, plain execve (no shell, no sway command parser). It gets a
        // private XDG_RUNTIME_DIR (0700, in the seat dir) and, when dbus-run-session exists, its
        // own D-Bus session: it sees none of the user's session sockets, so a browser cannot
        // hand the launch over to the user's running browser. sway keeps the real runtime dir
        // for its sockets; the app gets the Wayland socket as an absolute path.
        let app_runtime = dir.join("xdg-runtime");
        crate::startup::create_private_dir(&app_runtime)?;
        std::fs::set_permissions(&app_runtime, std::fs::Permissions::from_mode(0o700))?;
        let dbus = util::which("dbus-run-session");
        if dbus.is_some() && !program_exists(&spec.argv[0]) {
            return Err(coded(Code::NotFound, format!("cannot start {:?}: not found (not on PATH)", spec.argv[0])));
        }
        let (out, err) = log_file(&dir.join("app.log"))?;
        let mut cmd = match &dbus {
            Some(d) => {
                let mut c = Command::new(d);
                c.arg("--").args(&spec.argv);
                c
            }
            None => {
                let mut c = Command::new(&spec.argv[0]);
                c.args(&spec.argv[1..]);
                c
            }
        };
        cmd.env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY")
            .env_remove("SWAYSOCK")
            .env_remove("I3SOCK")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env("WAYLAND_DISPLAY", &socket)
            .env("XDG_RUNTIME_DIR", &app_runtime)
            .env("XDG_SESSION_TYPE", "wayland")
            .envs(spec.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .process_group(0);
        if let Some(d) = &x_display {
            cmd.env("DISPLAY", d);
        }
        die_with_parent(&mut cmd);
        let app = cmd.spawn().map_err(|e| {
            let code = if e.kind() == std::io::ErrorKind::NotFound { Code::NotFound } else { Code::Internal };
            coded(code, format!("cannot start {:?}: {e}", spec.argv[0]))
        })?;
        let pid = app.id();
        procs.app = Some(app);

        // --- wait for a window (an app that exits non-zero without one is an error).
        let app_log = dir.join("app.log");
        let deadline = Instant::now() + WINDOW_TIMEOUT;
        let window = loop {
            let all = get_tree(&ipc).map(|t| util::views(&t)).unwrap_or_default();
            let mine = all.iter().find(|v| v.pid == Some(pid)).or(all.first()).cloned();
            if mine.is_some() {
                break mine;
            }
            if let Some(Ok(Some(st))) = procs.app.as_mut().map(|c| c.try_wait()) {
                if !st.success() {
                    return Err(coded(
                        Code::NoWindow,
                        format!("{:?} exited ({st}) without showing a window: {}", spec.argv[0], util::log_tail(&app_log, LOG_TAIL)),
                    ));
                }
            }
            if Instant::now() >= deadline {
                break None;
            }
            std::thread::sleep(Duration::from_millis(100));
        };

        let seat = Seat {
            id: format!("app-{pid}"),
            pid,
            sway_pid,
            command: spec.argv.clone(),
            dir,
            runtime_dir,
            wayland_display,
            x_display,
            ipc,
            dbus_session: dbus.is_some(),
            size: (spec.width, spec.height),
            procs: Mutex::new(procs),
            pointer: Mutex::new(pointer),
            cursor: Mutex::new((None, 0)),
            last_wtype: Mutex::new(None),
        };
        Ok((seat, window))
    }

    /// Reply of `launch`.
    pub fn launch_reply(&self, window: Option<&View>) -> Value {
        json!({
            "app_id": self.id,
            "backend": "seat",
            "pid": self.pid,
            "sway_pid": self.sway_pid,
            "wayland_display": self.wayland_display,
            "display": self.x_display,
            "dbus_session": self.dbus_session,
            "size": { "width": self.size.0, "height": self.size.1 },
            "command": self.command,
            "window": window.map(view_json),
            "note": if window.is_none() { Some("no window yet after 10 s; the app is still running (screenshot or wait_idle to see)") } else { None },
        })
    }

    pub fn command_line(&self) -> String {
        util::shell_join(&self.command)
    }

    pub fn wayland_display(&self) -> &str {
        &self.wayland_display
    }

    /// The seat's windows (from sway's tree).
    pub fn views(&self) -> Vec<View> {
        get_tree(&self.ipc).map(|t| util::views(&t)).unwrap_or_default()
    }

    /// A command that runs a tool (wtype, grim, wayvnc) against this seat only.
    fn tool(&self, prog: &str) -> Command {
        let mut c = Command::new(prog);
        c.env("WAYLAND_DISPLAY", &self.wayland_display)
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY")
            .stdin(Stdio::null());
        c
    }

    fn wtype(&self, args: &[String]) -> Result<()> {
        // Every wtype run is a new virtual keyboard; an app may drop the first key of a run that
        // starts right after the previous one (seen with foot). Keep runs WTYPE_GAP apart.
        {
            let mut last = lock(&self.last_wtype);
            if let Some(t) = *last {
                let since = t.elapsed();
                if since < WTYPE_GAP {
                    std::thread::sleep(WTYPE_GAP - since);
                }
            }
            *last = None;
        }
        let out = self.tool("wtype").args(["-s", WTYPE_PRIME_MS]).args(args).output();
        *lock(&self.last_wtype) = Some(Instant::now());
        let out = out.map_err(|e| coded(Code::Internal, format!("cannot run wtype: {e}")))?;
        if !out.status.success() {
            return Err(coded(
                Code::Internal,
                format!("wtype {} failed ({}): {}", args.join(" "), out.status, String::from_utf8_lossy(&out.stderr).trim()),
            ));
        }
        Ok(())
    }

    fn with_pointer<T>(&self, f: impl FnOnce(&mut VPointer) -> Result<T>) -> Result<T> {
        let mut p = lock(&self.pointer);
        f(&mut *p).code(Code::Internal)
    }

    fn alive(&self) -> bool {
        let mut procs = lock(&self.procs);
        if !Procs::running(&mut procs.sway) {
            return false;
        }
        let app_running = Procs::running(&mut procs.app);
        drop(procs);
        app_running || !self.views().is_empty()
    }

    /// `view`: start (or stop) a VNC server on the seat so the owner can watch it. Loopback only,
    /// view-only (`--disable-input`).
    pub fn view(&self, enable: bool) -> Result<Value> {
        let mut procs = lock(&self.procs);
        if !enable {
            if let Some((c, _)) = procs.vnc.take() {
                kill_reap(c);
            }
            return Ok(json!({ "app_id": self.id, "viewing": false }));
        }
        let viewing = |port: u16| {
            json!({ "app_id": self.id, "viewing": true, "port": port, "url": format!("vnc://127.0.0.1:{port}"), "input": false })
        };
        if let Some((c, port)) = procs.vnc.as_mut() {
            if matches!(c.try_wait(), Ok(None)) {
                return Ok(viewing(*port));
            }
        }
        if let Some((mut old, _)) = procs.vnc.take() {
            let _ = old.wait();
        }
        if util::which("wayvnc").is_none() {
            return Err(coded(Code::Unsupported, "view needs wayvnc (sudo apt install wayvnc)"));
        }
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .and_then(|l| l.local_addr())
            .map(|a| a.port())
            .context("cannot find a free port")?;
        let log = self.dir.join("wayvnc.log");
        let (out, err) = log_file(&log)?;
        let mut cmd = self.tool("wayvnc");
        cmd.arg("--disable-input").arg("127.0.0.1").arg(port.to_string()).stdout(out).stderr(err);
        die_with_parent(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| coded(Code::Internal, format!("cannot start wayvnc: {e}")))?;
        std::thread::sleep(Duration::from_millis(500));
        if let Ok(Some(st)) = child.try_wait() {
            return Err(coded(Code::Internal, format!("wayvnc exited ({st}): {}", util::log_tail(&log, LOG_TAIL))));
        }
        procs.vnc = Some((child, port));
        eprintln!("winseatd: view {} on vnc://127.0.0.1:{port}", self.id);
        Ok(viewing(port))
    }
}

/// `$var` as sway sets it for its children (`WAYLAND_DISPLAY`, `DISPLAY` of its Xwayland), read
/// by having this sway (over its own IPC socket) exec a fixed echo into our temp dir. None when
/// it is empty or sway does not answer within 3 s. `var` is a constant name, never user input.
fn sway_env(ipc: &Path, dir: &Path, var: &str) -> Option<String> {
    let file = dir.join(format!("env-{var}"));
    let tmp = dir.join(format!("env-{var}.tmp"));
    let cmd = format!(
        "echo \"${var}\" > {} && mv {} {}",
        util::shell_quote(&tmp.to_string_lossy()),
        util::shell_quote(&tmp.to_string_lossy()),
        util::shell_quote(&file.to_string_lossy()),
    );
    if let Err(e) = swaymsg(ipc, &["exec", &cmd]) {
        eprintln!("winseatd: cannot ask sway for {var}: {e:#}");
        return None;
    }
    let deadline = Instant::now() + DISPLAY_TIMEOUT;
    while Instant::now() < deadline {
        if let Ok(s) = std::fs::read_to_string(&file) {
            let d = s.trim().to_string();
            return (!d.is_empty()).then_some(d);
        }
        std::thread::sleep(POLL);
    }
    None
}

pub fn view_json(v: &View) -> Value {
    json!({
        "title": v.title,
        "app_id": v.app_id,
        "pid": v.pid,
        "shell": v.shell,
        "focused": v.focused,
        "size": { "width": v.width, "height": v.height },
    })
}

fn button_code(b: Button) -> u32 {
    match b {
        Button::Left => wayland::BTN_LEFT,
        Button::Right => wayland::BTN_RIGHT,
        Button::Middle => wayland::BTN_MIDDLE,
    }
}

impl AppOps for Seat {
    fn id(&self) -> &str {
        &self.id
    }

    fn pid(&self) -> u32 {
        self.pid
    }

    fn backend(&self) -> &'static str {
        "seat"
    }

    /// Always the agent's: nobody can reach an invisible seat.
    fn ownership(&self) -> Result<Ownership> {
        Ok(Ownership { owner: "agent", mode: "seat", human: false })
    }

    fn size(&self) -> Result<(i32, i32)> {
        Ok((self.size.0 as i32, self.size.1 as i32))
    }

    fn capture(&self) -> Result<RgbImage> {
        let out = self
            .tool("grim")
            .args(["-t", "png", "-"])
            .output()
            .map_err(|e| coded(Code::Internal, format!("cannot run grim: {e}")))?;
        if !out.status.success() {
            let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let code = if Procs::running(&mut lock(&self.procs).sway) { Code::Internal } else { Code::NoWindow };
            return Err(coded(code, format!("grim failed ({}): {why}", out.status)));
        }
        capture::decode_png(&out.stdout).code(Code::Internal)
    }

    fn move_to(&self, x: i32, y: i32) -> Result<()> {
        self.with_pointer(|p| p.move_to(x, y))?;
        let (w, h) = self.size;
        let (cx, cy) = wayland::clamp_point(x, y, w, h);
        lock(&self.cursor).0 = Some((cx as i32, cy as i32));
        Ok(())
    }

    fn button(&self, button: Button, down: bool) -> Result<()> {
        self.with_pointer(|p| p.button(button_code(button), down))?;
        let mut c = lock(&self.cursor);
        if down {
            c.1 |= button.bit();
        } else {
            c.1 &= !button.bit();
        }
        Ok(())
    }

    fn click(&self, button: Button, hold_ms: u32) -> Result<()> {
        self.button(button, true)?;
        std::thread::sleep(Duration::from_millis(hold_ms as u64));
        self.button(button, false)
    }

    fn wheel(&self, amount: i64, horizontal: bool) -> Result<()> {
        // Ours: positive = up/away (vertical), right (horizontal). Wayland: positive = down/right.
        let notches = i32::try_from(amount).map_err(|_| anyhow!("amount {amount} is out of range"))?;
        let wl = if horizontal { notches } else { -notches };
        self.with_pointer(|p| p.scroll(wl, horizontal))
    }

    fn key_down(&self, key: Key) -> Result<()> {
        let sym = keysym::keysym(key)?;
        let mut args = keysym::down_args(key)?;
        args.push("-s".into());
        args.push(HOLD_FOREVER_MS.to_string());
        let mut procs = lock(&self.procs);
        if let Some(c) = procs.held.get_mut(sym) {
            if matches!(c.try_wait(), Ok(None)) {
                return Ok(());
            }
        }
        let mut child = self
            .tool("wtype")
            .args(["-s", WTYPE_PRIME_MS])
            .args(&args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| coded(Code::Internal, format!("cannot run wtype: {e}")))?;
        std::thread::sleep(HOLD_SETTLE);
        if let Ok(Some(st)) = child.try_wait() {
            return Err(coded(Code::Internal, format!("wtype {} exited at once ({st})", args.join(" "))));
        }
        if let Some(old) = procs.held.insert(sym, child) {
            kill_reap(old);
        }
        Ok(())
    }

    fn key_up(&self, key: Key) -> Result<()> {
        let sym = keysym::keysym(key)?;
        let holder = lock(&self.procs).held.remove(sym);
        if let Some(c) = holder {
            kill_reap(c);
        }
        // Also an explicit release (harmless if the key is already up).
        self.wtype(&keysym::up_args(key)?)
    }

    fn tap(&self, key: Key, hold_ms: u32) -> Result<()> {
        self.wtype(&keysym::tap_args(key, hold_ms)?)
    }

    fn combo(&self, keys: &[Key], hold_ms: u32) -> Result<()> {
        self.wtype(&keysym::combo_args(keys, hold_ms)?)
    }

    /// Runs of text go through `wtype -- <text>` (wtype builds a keymap for any character, so
    /// Hebrew, Russian and emoji work); Enter and Tab are key presses. `hold_ms` does not apply
    /// (wtype has no per-key hold); `delay` is wtype's `-d` and the pause between runs.
    fn type_text(&self, text: &str, _hold_ms: u32, delay: Duration) -> Result<Value> {
        let items = keys::text_to_items(text)?;
        let delay_ms = delay.as_millis().to_string();
        for (i, seg) in keysym::text_segments(text).into_iter().enumerate() {
            if i > 0 && !delay.is_zero() {
                std::thread::sleep(delay);
            }
            let mut args: Vec<String> = Vec::new();
            match seg {
                Segment::Text(t) => {
                    if !delay.is_zero() {
                        args.push("-d".into());
                        args.push(delay_ms.clone());
                    }
                    args.push("--".into());
                    args.push(t);
                }
                Segment::Key(k) => {
                    args.push("-k".into());
                    args.push(k.into());
                }
            }
            self.wtype(&args)?;
        }
        Ok(typed_counts(&items))
    }

    fn set_owner(&self, owner: &str) -> Result<Value> {
        match owner {
            "agent" => Ok(json!({ "owner": "agent", "mode": "seat" })),
            "human" | "auto" => Err(coded(
                Code::Unsupported,
                "on Linux the app runs in its own invisible seat; the human cannot take it (use view to watch it)",
            )),
            o => bail!("bad owner {o:?} (agent, human, auto)"),
        }
    }

    fn state(&self) -> Result<Value> {
        let (pos, buttons) = *lock(&self.cursor);
        let views = self.views();
        Ok(json!({
            "app_id": self.id,
            "pid": self.pid,
            "backend": "seat",
            "mode": "seat",
            "owner": "agent",
            "cursor": pos.map(|(x, y)| json!({ "x": x, "y": y })),
            "buttons": {
                "left": buttons & Button::Left.bit() != 0,
                "right": buttons & Button::Right.bit() != 0,
                "middle": buttons & Button::Middle.bit() != 0,
            },
            "focus_faked": true,
            "alive": self.alive(),
            "hwnd": null,
            "size": { "width": self.size.0, "height": self.size.1 },
            "wayland_display": self.wayland_display,
            "display": self.x_display,
            "sway_pid": self.sway_pid,
            "windows": views.iter().map(view_json).collect::<Vec<_>>(),
        }))
    }

    fn close(&self) -> Value {
        lock(&self.procs).kill_all();
        json!({ "note": "the app and its seat (sway) were stopped" })
    }

    /// Every Linux app is started by `launch` (there is no attach).
    fn launched(&self) -> bool {
        true
    }

    /// `close` already stopped the app and its seat; nothing more to do.
    fn terminate(&self) -> Value {
        json!({ "closed": true })
    }
}

/// Required tools for `launch`, and optional ones.
pub const REQUIRED_TOOLS: &[&str] = &["sway", "swaymsg", "grim", "wtype"];
pub const OPTIONAL_TOOLS: &[&str] = &["Xwayland", "wayvnc", "dbus-run-session"];

/// Names of required tools missing from PATH.
pub fn missing_tools() -> Vec<&'static str> {
    REQUIRED_TOOLS.iter().copied().filter(|t| util::which(t).is_none()).collect()
}

/// One message naming what is missing and the apt packages to install.
pub fn tools_message(missing: &[&str]) -> String {
    let optional: Vec<&str> = OPTIONAL_TOOLS.iter().copied().filter(|t| util::which(t).is_none()).collect();
    let mut s = format!(
        "launch needs {} on PATH; missing: {}. Install: sudo apt install sway grim wtype",
        REQUIRED_TOOLS.join(", "),
        missing.join(", ")
    );
    if !optional.is_empty() {
        s.push_str(&format!(
            " (optional, missing: {} — sudo apt install xwayland wayvnc dbus: X11 apps, view, a private D-Bus session per app)",
            optional.join(", ")
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_args() {
        let ok = parse_launch(Some(&json!(["foot", "-e", "htop"])), None, None, None).unwrap();
        assert_eq!(ok.argv, vec!["foot", "-e", "htop"]);
        assert_eq!((ok.width, ok.height), (DEFAULT_WIDTH, DEFAULT_HEIGHT));
        assert!(ok.env.is_empty());

        let s = parse_launch(Some(&json!(["foot"])), Some(1024), Some(700), Some(&json!({"LANG": "he_IL.UTF-8", "_X1": ""})))
            .unwrap();
        assert_eq!((s.width, s.height), (1024, 700));
        assert_eq!(s.env, vec![("LANG".to_string(), "he_IL.UTF-8".to_string()), ("_X1".to_string(), String::new())]);

        let bad = |c: Value, w: Option<u64>, e: Option<Value>| parse_launch(Some(&c), w, None, e.as_ref()).is_err();
        assert!(parse_launch(None, None, None, None).is_err());
        assert!(bad(json!("foot -e htop"), None, None)); // a string, not argv
        assert!(bad(json!([]), None, None));
        assert!(bad(json!([""]), None, None));
        assert!(bad(json!(["foot", 3]), None, None));
        assert!(bad(json!(["fo\u{0}ot"]), None, None));
        assert!(bad(json!(["foot"]), Some(10), None));
        assert!(bad(json!(["foot"]), Some(100_000), None));
        assert!(bad(json!(["foot"]), None, Some(json!({"WAYLAND_DISPLAY": "wayland-0"}))));
        assert!(bad(json!(["foot"]), None, Some(json!({"DISPLAY": ":0"}))));
        assert!(bad(json!(["foot"]), None, Some(json!({"1BAD": "x"}))));
        assert!(bad(json!(["foot"]), None, Some(json!({"A=B": "x"}))));
        assert!(bad(json!(["foot"]), None, Some(json!({"A": 1}))));
        assert!(bad(json!(["foot"]), None, Some(json!(["A=1"]))));
        // Hebrew/Russian arguments pass unchanged, in logical order.
        let h = parse_launch(Some(&json!(["foot", "-T", "שלום Привет 42"])), None, None, None).unwrap();
        assert_eq!(h.argv[2], "שלום Привет 42");
    }

    #[test]
    fn config_text() {
        let c = sway_config(1024, 700);
        assert!(c.starts_with("output HEADLESS-1 resolution 1024x700 position 0 0\n"));
        assert!(c.contains("default_border none\n"));
        assert!(!c.contains("fullscreen"));
        assert!(c.contains("seat * hide_cursor 0\n"));
    }

    #[test]
    fn tools_message_names_packages() {
        let m = tools_message(&["wtype"]);
        assert!(m.contains("missing: wtype"));
        assert!(m.contains("sudo apt install sway grim wtype"));
        assert_eq!(button_code(Button::Left), 0x110);
    }
}
