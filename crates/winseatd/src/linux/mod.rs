//! Linux backend ("seat"): every app is started by winseatd (`launch`) inside its own headless
//! sway — its own seat, cursor, keyboard and focus, invisible, so the owner's desktop is never
//! touched. Same tools, replies and error codes as on Windows; differences:
//!
//! * `attach` → `unsupported` (an existing process cannot be moved onto a seat): use `launch`.
//! * owner is always `agent` (`set_owner human|auto` → `unsupported`); `focus_faked` is true.
//! * `list_windows` lists the seats' windows, never the owner's desktop.
//! * `view` starts a loopback, view-only VNC server (wayvnc) on a seat so the owner can watch.
//!
//! Needs `sway`, `swaymsg`, `grim`, `wtype` on PATH (optional: `Xwayland` for X11 apps,
//! `wayvnc` for `view`, `dbus-run-session` for a private D-Bus session per app).

pub mod keysym;
pub mod seat;
pub mod util;
pub mod wayland;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, bail};
use serde_json::json;

use crate::error::{Code, CodeExt, coded};
use crate::registry::{Args, Core, Output, lock};
use crate::{deny, winutil};

pub use seat::Seat as App;

/// Linux settings: none (each seat asks its own sway for its sockets, so launches may run in
/// parallel).
pub struct Config;

impl Config {
    /// `--dll` has no meaning on Linux.
    pub fn new(_dll: Option<PathBuf>) -> Config {
        Config
    }

    /// `--helper` has no meaning on Linux.
    pub fn set_helper(&mut self, _helper: Option<PathBuf>) {}
}

impl Core {
    /// The seats' windows (never the owner's desktop).
    pub(crate) fn list_windows(&self, a: &Args) -> Result<Output> {
        let filter = a.str("filter")?.map(|f| f.to_lowercase());
        let exe_filter = a.str("exe")?;
        let seats: Vec<Arc<App>> = lock(&self.apps).values().cloned().collect();
        let mut out = Vec::new();
        for s in seats {
            for v in s.views() {
                let exe_path = v.pid.and_then(winutil::process_exe);
                let exe = exe_path.as_deref().map(winutil::file_name).or(v.app_id.as_deref()).unwrap_or("").to_string();
                if let Some(f) = &filter {
                    if !v.title.to_lowercase().contains(f.as_str()) && !exe.to_lowercase().contains(f.as_str()) {
                        continue;
                    }
                }
                if let Some(q) = exe_filter {
                    if !winutil::exe_matches(q, exe_path.as_deref().unwrap_or(&exe)) {
                        continue;
                    }
                }
                out.push(json!({
                    "hwnd": null,
                    "pid": v.pid,
                    "title": v.title,
                    "exe": exe,
                    "exe_path": exe_path,
                    "bits": null,
                    "size": { "width": v.width, "height": v.height },
                    "app_id": s.id,
                    "wayland_display": s.wayland_display(),
                    "wayland_app_id": v.app_id,
                    "shell": v.shell,
                    "focused": v.focused,
                }));
            }
        }
        Ok(Output::of(json!({ "windows": out })))
    }

    pub(crate) fn attach(&self, _a: &Args) -> Result<Output> {
        Err(coded(
            Code::Unsupported,
            "attach is not available on Linux: an existing process cannot be moved onto a seat. \
             Start the app with launch {\"command\": [\"prog\", \"arg\", ...]} so it gets its own seat",
        ))
    }

    /// `launch {command:[argv...], width?, height?, env?}`: new headless sway + the app on it.
    pub(crate) fn launch(&self, a: &Args) -> Result<Output> {
        if a.get("cwd").is_some() || a.get("find").is_some() {
            bail!("cwd and find are Windows-only launch arguments");
        }
        let spec = seat::parse_launch(a.get("command"), a.u64("width")?, a.u64("height")?, a.get("env"))?;
        deny::check_launch(&spec.argv[0])?;
        let missing = seat::missing_tools();
        if !missing.is_empty() {
            return Err(coded(Code::Unsupported, seat::tools_message(&missing)));
        }
        let (seat, window) = seat::Seat::launch(&spec).code(Code::Internal)?;
        let reply = seat.launch_reply(window.as_ref());
        eprintln!(
            "winseatd: launch {} backend=seat display={} size={}x{} title={} command={}",
            seat.id,
            seat.wayland_display(),
            spec.width,
            spec.height,
            winutil::isolate(window.as_ref().map(|w| w.title.as_str()).unwrap_or("")),
            winutil::isolate(&seat.command_line()),
        );
        lock(&self.apps).insert(seat.id.clone(), Arc::new(seat));
        Ok(Output::of(reply))
    }

    /// `view {app_id, enable?}`: VNC on 127.0.0.1 so the owner can watch a seat (view-only).
    pub(crate) fn view(&self, a: &Args) -> Result<Output> {
        let seat = self.app(a)?;
        let enable = a.bool("enable")?.unwrap_or(true);
        Ok(Output::of(seat.view(enable)?))
    }
}

/// Startup check: warn (stderr) when the tools `launch` needs are missing.
pub fn check_tools() {
    let missing = seat::missing_tools();
    if !missing.is_empty() {
        eprintln!("winseatd: WARNING: {}", seat::tools_message(&missing));
    }
}

/// Block SIGTERM/SIGINT/SIGHUP in this thread (call first in main, before any thread starts:
/// threads inherit the mask) and return the set for [`spawn_signal_thread`].
pub fn block_exit_signals() -> Result<libc::sigset_t> {
    // SAFETY: sigset manipulation on a local; pthread_sigmask on the calling thread.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::sigaddset(&mut set, libc::SIGHUP);
        let r = libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        if r != 0 {
            bail!("pthread_sigmask failed: {}", std::io::Error::from_raw_os_error(r));
        }
        Ok(set)
    }
}

/// Block until one of `set` arrives; returns the signal number.
fn wait_for_signal(set: &libc::sigset_t) -> libc::c_int {
    loop {
        let mut sig: libc::c_int = 0;
        // SAFETY: set is a valid, initialized sigset; sig a valid out pointer.
        if unsafe { libc::sigwait(set, &mut sig) } == 0 {
            return sig;
        }
    }
}

/// A thread that waits for one of `set` and then stops every seat and exits (128 + signal).
pub fn spawn_signal_thread(set: libc::sigset_t, core: Arc<Core>) -> Result<()> {
    std::thread::Builder::new().name("signals".into()).spawn(move || {
        let sig = wait_for_signal(&set);
        eprintln!("winseatd: signal {sig}; stopping all seats");
        core.shutdown();
        crate::startup::remove_own_token();
        std::process::exit(128 + sig);
    })?;
    Ok(())
}

/// Is process `pid` still there? (kill(pid, 0): only ESRCH means gone.)
pub fn pid_alive(pid: u32) -> bool {
    let Ok(p) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if p <= 0 {
        return false;
    }
    // SAFETY: signal 0 only checks for existence/permission.
    let r = unsafe { libc::kill(p, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::code_of;
    use serde_json::{Value, json};

    #[test]
    fn linux_tool_codes() {
        let core = Core::new(None);
        let code = |tool: &str, args: Value| code_of(&core.call(tool, &args).unwrap_err());
        assert_eq!(code("attach", json!({"pid": 1})), Code::Unsupported);
        assert_eq!(code("attach", json!({"backend": "sandbox", "pid": 4})), Code::Unsupported);
        assert_eq!(code("launch", json!({})), Code::BadRequest);
        assert_eq!(code("launch", json!({"command": "foot"})), Code::BadRequest);
        assert_eq!(code("launch", json!({"command": ["foot"], "width": 5})), Code::BadRequest);
        assert_eq!(code("launch", json!({"command": ["foot"], "env": {"WAYLAND_DISPLAY": "wayland-0"}})), Code::BadRequest);
        assert_eq!(code("launch", json!({"command": ["/usr/bin/sudo", "foot"]})), Code::Denied);
        assert_eq!(code("launch", json!({"command": ["winseatd"]})), Code::Denied);
        assert_eq!(code("view", json!({"app_id": "app-1"})), Code::NotFound);
        assert!(core.call("list_windows", &Value::Null).unwrap().data["windows"].as_array().unwrap().is_empty());
    }

    #[test]
    fn pids() {
        assert!(pid_alive(std::process::id()));
        assert!(!pid_alive(0));
        assert!(!pid_alive(u32::MAX));
    }
}
