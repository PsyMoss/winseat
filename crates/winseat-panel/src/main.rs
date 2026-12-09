//! Winseat panel: a small window with every app attached to a running winseatd, who owns it and
//! its counters.
//!
//!     winseat-panel [--top] [--full] [--port N] [--token-file PATH] [--token T --port N]
//!
//! Finds winseatd like `winseatd status` does (src/daemon.rs), but asks every running one for
//! `status` every second on a background thread, merges their apps and pushes the result to the
//! UI with `slint::invoke_from_event_loop`. Clicking `agent | auto | you` on a row calls
//! `set_owner` on that row's daemon on another background thread.

// No console window for the release build on Windows.
#![cfg_attr(all(windows, not(debug_assertions), not(test)), windows_subsystem = "windows")]

mod daemon;
mod single;
mod tray;
mod view;

slint::include_modules!();

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc, PhysicalPosition, SharedString, VecModel};

use daemon::{Daemon, Given};

const POLL: Duration = Duration::from_secs(1);
/// Burn-in offset and dimming are checked this often.
const TICK: Duration = Duration::from_millis(500);
const SLINT_URL: &str = "https://slint.dev";
const USAGE: &str = "usage: winseat-panel [--top] [--full] [--port N] [--token-file PATH] [--token T (needs --port)]";

#[cfg(windows)]
const MONO: &str = "Consolas";
#[cfg(target_os = "macos")]
const MONO: &str = "Menlo";
#[cfg(all(not(windows), not(target_os = "macos")))]
const MONO: &str = "DejaVu Sans Mono";

#[derive(Debug, Default, PartialEq, Eq)]
struct Args {
    /// Open the full view (the default is the compact one).
    full: bool,
    given: Given,
    top: bool,
}

/// `Ok(None)` for `--help`.
fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Result<Option<Args>, String> {
    fn value(inline: Option<String>, it: &mut impl Iterator<Item = String>, name: &str) -> Result<String, String> {
        inline.or_else(|| it.next()).ok_or_else(|| format!("{name} needs a value"))
    }
    let mut a = Args::default();
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n.to_string(), Some(v.to_string())),
            _ => (arg.clone(), None),
        };
        match name.as_str() {
            "--top" if inline.is_none() => a.top = true,
            "--full" if inline.is_none() => a.full = true,
            "--port" => {
                let v = value(inline, &mut it, &name)?;
                let p = v.parse::<u16>().ok().filter(|p| *p != 0).ok_or_else(|| format!("bad --port {v:?}"))?;
                a.given.port = Some(p);
            }
            "--token" => a.given.token = Some(value(inline, &mut it, &name)?),
            "--token-file" => a.given.token_file = Some(PathBuf::from(value(inline, &mut it, &name)?)),
            "-h" | "--help" => return Ok(None),
            _ => return Err(format!("unknown argument {arg:?}\n{USAGE}")),
        }
    }
    // A typed token goes only to a typed port, never to ports found by scanning.
    if a.given.token.is_some() && a.given.port.is_none() {
        return Err("--token needs --port (without them each port gets only its own token file)".into());
    }
    Ok(Some(a))
}

fn main() {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(Some(a)) => a,
        Ok(None) => {
            println!("{USAGE}");
            return;
        }
        Err(e) => {
            eprintln!("winseat-panel: {e}");
            std::process::exit(2);
        }
    };
    // One panel per session: a second start shows the running one and exits.
    let single::Start::First(instance) = single::start() else { return };
    if let Err(e) = run(args, instance) {
        eprintln!("winseat-panel: {e}");
        std::process::exit(1);
    }
}

/// State shared by the UI thread, the poller and the set_owner threads.
struct Shared {
    /// `(app_id, daemon)` of every row of the last poll.
    owners: Mutex<Vec<(String, Daemon)>>,
    /// Last data change or pointer presence (dimming).
    last_change: Mutex<Instant>,
}

fn run(args: Args, instance: single::Instance) -> Result<(), slint::PlatformError> {
    let ui = PanelWindow::new()?;
    ui.set_top(args.top);
    ui.set_compact(!args.full);
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    ui.set_mono_font(MONO.into());
    ui.set_rows(ModelRc::new(VecModel::<RowData>::default()));

    let pos_file = daemon::panel_file();
    if let Some((x, y)) = pos_file.as_deref().and_then(daemon::load_position) {
        ui.window().set_position(PhysicalPosition::new(x, y));
    }

    let shared = Arc::new(Shared { owners: Mutex::new(Vec::new()), last_change: Mutex::new(Instant::now()) });
    let (wake_tx, wake_rx) = mpsc::channel::<()>();

    ui.on_set_owner({
        let shared = shared.clone();
        move |port: i32, app_id: SharedString, label: SharedString| {
            let Some(owner) = view::owner_value(label.as_str()) else { return };
            let Ok(port) = u16::try_from(port) else { return };
            let Some(d) = daemon::daemon_for(&shared.owners.lock().unwrap(), port, app_id.as_str()) else { return };
            let app_id = app_id.to_string();
            let wake = wake_tx.clone();
            std::thread::spawn(move || {
                if let Err(e) = daemon::post(&d, "set_owner", &json!({ "app_id": app_id, "owner": owner })) {
                    eprintln!("winseat-panel: set_owner {app_id} {owner}: {e}");
                }
                // Show the new owner at once instead of within a second.
                let _ = wake.send(());
            });
        }
    });

    ui.on_drag_by({
        let weak = ui.as_weak();
        move |dx, dy| {
            let Some(ui) = weak.upgrade() else { return };
            let w = ui.window();
            let s = w.scale_factor();
            let p = w.position();
            w.set_position(PhysicalPosition::new(p.x + (dx * s).round() as i32, p.y + (dy * s).round() as i32));
        }
    });

    let save = {
        let weak = ui.as_weak();
        let pos_file = pos_file.clone();
        move || {
            if let (Some(ui), Some(f)) = (weak.upgrade(), pos_file.as_deref()) {
                let p = ui.window().position();
                daemon::save_position(f, p.x, p.y);
            }
        }
    };
    ui.on_drag_done(save.clone());

    // "–" collapses the panel to the mouse icon in the .slint itself (`mini`); nothing to do here.
    ui.on_minimize(|| {});

    // The tray icon (Windows): click toggles the window, the menu has Show/Hide and Quit. With it,
    // "x" hides the panel to the tray; without it (other systems, or no icon) "x" quits.
    let tray = tray::Tray::new();
    let has_tray = tray.is_some();
    ui.on_close_panel({
        let weak = ui.as_weak();
        let save = save.clone();
        move || {
            save();
            if let Some(ui) = weak.upgrade() {
                let _ = ui.hide();
            }
            if !has_tray {
                let _ = slint::quit_event_loop();
            }
        }
    });
    // Tray clicks and show requests from a second start, polled together.
    let tray_timer = slint::Timer::default();
    tray_timer.start(slint::TimerMode::Repeated, Duration::from_millis(150), {
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if instance.show_requested() {
                let _ = ui.show();
                ui.window().set_minimized(false);
            }
            if let Some(tray) = &tray {
                match tray.poll() {
                    tray::Action::None => {}
                    tray::Action::Toggle => {
                        if ui.window().is_visible() {
                            save();
                            let _ = ui.hide();
                        } else {
                            let _ = ui.show();
                        }
                    }
                    tray::Action::Quit => {
                        save();
                        let _ = ui.hide();
                        let _ = slint::quit_event_loop();
                    }
                }
            }
        }
    });

    ui.on_open_slint(open_slint_site);

    // Burn-in care: offset every 3 minutes, dim after a quiet minute.
    let started = Instant::now();
    let ticker = slint::Timer::default();
    ticker.start(slint::TimerMode::Repeated, TICK, {
        let weak = ui.as_weak();
        let shared = shared.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let now = Instant::now();
            let mut last = shared.last_change.lock().unwrap();
            if ui.get_hovering() {
                *last = now;
            }
            ui.set_quiet(view::should_dim(now - *last, ui.get_hovering()));
            let (ox, oy) = view::burn_offset(now - started);
            ui.set_ox(ox);
            ui.set_oy(oy);
        }
    });

    let poller = {
        let weak = ui.as_weak();
        let shared = shared.clone();
        let given = args.given;
        std::thread::Builder::new()
            .name("winseat-panel-poll".into())
            .spawn(move || poll_loop(given, shared, wake_rx, weak))
            .map_err(|e| slint::PlatformError::Other(format!("cannot start the poll thread: {e}")))?
    };
    drop(poller); // detached: ends with the process

    ui.show()?;
    // Not `ui.run()`: with a tray icon the loop must outlive a hidden window.
    slint::run_event_loop_until_quit()
}

/// Asks every daemon for `status` every second (or at once after a `set_owner`) and pushes
/// every change to the UI.
fn poll_loop(given: Given, shared: Arc<Shared>, wake: Receiver<()>, weak: slint::Weak<PanelWindow>) {
    let mut last: Option<Option<Poll>> = None;
    loop {
        let now = fetch(&given, &shared);
        if last.as_ref() != Some(&now) {
            *shared.last_change.lock().unwrap() = Instant::now();
            let shown = now.as_ref().map(|p| view::panel_view(&p.status, &p.ports, &p.row_ports));
            let weak = weak.clone();
            let pushed = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    apply(&ui, shown);
                }
            });
            if pushed.is_err() {
                return; // the event loop is gone
            }
            last = Some(now);
        }
        match wake.recv_timeout(POLL) {
            Ok(()) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => std::thread::sleep(POLL),
        }
    }
}

/// What one poll shows.
#[derive(Debug, PartialEq)]
struct Poll {
    /// Daemons that answered.
    ports: Vec<u16>,
    /// The daemon of each app row, in row order.
    row_ports: Vec<u16>,
    status: Value,
}

/// One poll of every candidate: the merged status and its ports; remembers each row's daemon.
fn fetch(given: &Given, shared: &Shared) -> Option<Poll> {
    let dir = daemon::data_dir();
    let replies = daemon::find_all(given, dir.as_deref(), daemon::status).unwrap_or_default();
    let merged = daemon::merge(&replies);
    *shared.owners.lock().unwrap() = merged.as_ref().map(|m| m.owners.clone()).unwrap_or_default();
    merged.map(|m| Poll { row_ports: m.row_ports(), ports: m.ports, status: m.status })
}

fn apply(ui: &PanelWindow, shown: Option<view::PanelView>) {
    ui.set_quiet(false);
    let Some(v) = shown else {
        ui.set_running(false);
        set_rows(ui, Vec::new());
        return;
    };
    ui.set_running(true);
    ui.set_windows_text(v.windows.into());
    ui.set_devices_short(v.devices_short.into());
    ui.set_devices_text(v.devices.into());
    ui.set_address_text(v.address.into());
    set_rows(ui, v.rows.into_iter().map(row_data).collect());
}

/// Same number of rows: update them in place (no rebuilt items); otherwise replace the list.
fn set_rows(ui: &PanelWindow, rows: Vec<RowData>) {
    let model = ui.get_rows();
    if let Some(vm) = model.as_any().downcast_ref::<VecModel<RowData>>() {
        if vm.row_count() == rows.len() {
            for (i, r) in rows.into_iter().enumerate() {
                vm.set_row_data(i, r);
            }
        } else {
            vm.set_vec(rows);
        }
        return;
    }
    ui.set_rows(ModelRc::new(VecModel::from(rows)));
}

fn row_data(r: view::RowView) -> RowData {
    let parts: Vec<PartData> =
        r.counters.into_iter().map(|(label, value)| PartData { label: label.into(), value: value.into() }).collect();
    RowData {
        app_id: r.app_id.into(),
        port: i32::from(r.port),
        name: r.name.into(),
        rtl: r.rtl,
        file: r.file.into(),
        counters: ModelRc::new(VecModel::from(parts)),
        hint: r.hint,
        owner: r.owner.into(),
    }
}

/// Opens the fixed Slint URL (attribution link) in the default browser.
fn open_slint_site() {
    #[cfg(windows)]
    let r = std::process::Command::new("explorer").arg(SLINT_URL).spawn();
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg(SLINT_URL).spawn();
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let r = std::process::Command::new("xdg-open").arg(SLINT_URL).spawn();
    if let Err(e) = r {
        eprintln!("winseat-panel: cannot open {SLINT_URL}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(a: &[&str]) -> Result<Option<Args>, String> {
        parse_args(a.iter().map(|s| s.to_string()))
    }

    #[test]
    fn flags() {
        assert_eq!(parse(&[]).unwrap(), Some(Args::default()));
        let a = parse(&["--top", "--port", "47811", "--token=t"]).unwrap().unwrap();
        assert!(a.top);
        assert_eq!(a.given, Given { port: Some(47811), token: Some("t".into()), token_file: None });
        let a = parse(&["--token-file", "x/token-5.txt"]).unwrap().unwrap();
        assert_eq!(a.given.token_file, Some(PathBuf::from("x/token-5.txt")));
        assert_eq!(parse(&["--help"]).unwrap(), None);
        assert!(parse(&["--token", "t"]).unwrap_err().contains("--token needs --port"));
        assert!(parse(&["--port", "0"]).is_err());
        assert!(parse(&["--port", "x"]).is_err());
        assert!(parse(&["--port"]).is_err());
        assert!(parse(&["--top=1"]).is_err());
        assert!(parse(&["--bogus"]).is_err());
    }
}
