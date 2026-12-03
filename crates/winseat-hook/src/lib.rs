//! winseat_hook.dll — lives inside the game: hooks, virtual input state, pipe server.
//!
//! DllMain only starts an init thread (no heavy work under the loader lock). The init thread
//! opens the log, installs the API hooks, starts the pipe server, finds and subclasses the game
//! window, then stays as a watcher (window re-creation, auto-mode hand-back, late dinput loads).

mod beacon;
mod commands;
mod cursor;
mod dinput;
mod hooks;
mod keyboard;
mod pipe;
mod rawinput;
mod state;
mod window;
mod xinput;

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use winseat_proto::Mode;
use windows_sys::Win32::Foundation::{CloseHandle, HMODULE};
use windows_sys::Win32::System::LibraryLoader::DisableThreadLibraryCalls;
use windows_sys::Win32::System::Threading::CreateThread;

use hooks::guard;

const DLL_PROCESS_ATTACH: u32 = 1;

static STARTED: AtomicBool = AtomicBool::new(false);

#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllMain(hinst: HMODULE, reason: u32, _reserved: *mut c_void) -> i32 {
    guard(
        || 1,
        || {
            if reason == DLL_PROCESS_ATTACH && !STARTED.swap(true, Ordering::AcqRel) {
                unsafe {
                    DisableThreadLibraryCalls(hinst);
                    let t = CreateThread(null(), 0, Some(init_thread), null(), 0, null_mut());
                    if !t.is_null() {
                        CloseHandle(t);
                    }
                }
            }
            1
        },
    )
}

unsafe extern "system" fn init_thread(_param: *mut c_void) -> u32 {
    guard(|| 0, || {
        run();
        0
    })
}

fn init_log() {
    let path = std::env::temp_dir().join(format!("winseat-{}.log", std::process::id()));
    if let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = simplelog::WriteLogger::init(
            log::LevelFilter::Info,
            simplelog::Config::default(),
            f,
        );
    }
    std::panic::set_hook(Box::new(|info| log::error!("panic: {info}")));
}

fn run() {
    init_log();
    log::info!(
        "winseat_hook {} loaded into pid {} ({}-bit)",
        env!("CARGO_PKG_VERSION"),
        std::process::id(),
        usize::BITS
    );

    let user32 = hooks::loaded_module(b"user32.dll\0");
    if user32.is_null() {
        log::error!("user32.dll not loaded; user32 hooks skipped");
    } else {
        hooks::begin_batch();
        unsafe {
            cursor::install(user32);
            keyboard::install(user32);
            window::install_focus_hooks(user32);
            rawinput::install(user32);
        }
        hooks::end_batch();
    }
    if std::env::var_os("WINSEAT_EARLY").is_some() {
        // Early injection (`launch {early: true}`): the app is frozen until our pipe is up, and it
        // has not loaded DirectInput yet. Load it now, so the hooks are in before its first
        // DirectInput call (its cooperative level is then forced to background, non-exclusive).
        dinput::preload();
    }
    dinput::install_loaded();
    pipe::spawn();

    let mut tick: u32 = 0;
    loop {
        guard(|| (), || watch(tick));
        tick = tick.wrapping_add(1);
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Attaches to `hwnd`: subclass, publish (state::update syncs the virtual cursor when this
/// makes the bot active), wake if not foreground.
fn attach_window(hwnd: usize) {
    let ok = window::subclass(hwnd);
    log::info!("game window {hwnd:#x} (subclassed: {ok})");
    state::update(|s| s.hwnd = hwnd);
    if state::bot_active() && window::real_foreground() != hwnd {
        commands::wake(hwnd);
        log::info!("game not foreground: sent wake");
    }
}

/// One watcher tick (every 100 ms).
fn watch(tick: u32) {
    // The beacon beats once a second, also while detached (it then says so).
    if tick % 10 == 0 {
        beacon::beat();
    }
    let (detached, hwnd, mode, auto_human) = {
        let s = state::lock();
        (s.detached, s.hwnd, s.mode, s.auto_human)
    };
    if detached {
        return;
    }
    if tick % 10 == 0 {
        dinput::install_loaded();
    }

    if hwnd == 0 {
        if tick % 2 == 0 {
            let (found, _) = window::find_game_window();
            if found != 0 {
                attach_window(found);
            }
        }
        return;
    }

    if !window::is_window(hwnd) {
        log::warn!("game window {hwnd:#x} destroyed");
        window::unsubclass();
        state::update(|s| s.hwnd = 0);
        return;
    }

    // A bigger window appeared (e.g. launcher/splash first): move over if we can unhook cleanly.
    if tick % 20 == 0 {
        let (found, area) = window::find_game_window();
        if found != 0 && found != hwnd && area > window::window_area(hwnd) {
            log::info!("larger window {found:#x} appeared");
            if window::unsubclass() {
                attach_window(found);
                return;
            }
            // Could not restore the old proc; keep the old window.
            window::subclass(hwnd);
        }
    }

    // Auto mode: the owner switched away — the bot gets the game back.
    if mode == Mode::Auto && auto_human && window::real_foreground() != hwnd {
        state::update(|s| s.auto_human = false);
    }

    // Subclassing failed earlier: retry now and then.
    if tick % 50 == 0 && window::subclassed_window() != hwnd {
        window::subclass(hwnd);
    }
}
