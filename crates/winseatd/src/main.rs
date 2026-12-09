//! winseatd — Winseat agent daemon (API.md), Windows, Linux and macOS.
//!
//! ```text
//! winseatd [serve] [--port 47800|0] [--token <t> | --token-file <path> | --no-token]
//!                  [--ready-file <path>] [--dll <path>]          # HTTP/JSON on 127.0.0.1 only
//! winseatd mcp [--dll <path>]                                    # MCP server on stdin/stdout
//! winseatd status [--json] | watch [--interval-ms 1000]          # table of a running winseatd
//! winseatd owner <app_id|pid|title> <agent|auto|you>             # set_owner from the shell
//! ```
//!
//! Both doors call `registry::Core`. Once the HTTP listener is bound, exactly one line goes to
//! stdout: `winseatd ready http://127.0.0.1:<port> pid=<pid> bits=<32|64>[ token_file=<path>]`.
//! Everything else goes to stderr. `status`, `watch` and `owner` are clients (`cli.rs`) of a
//! winseatd already running.

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
compile_error!("winseatd supports Windows, Linux and macOS only");

mod backend;
mod capture;
mod cli;
mod deny;
mod devices;
mod error;
mod http;
mod keys;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod mcp;
#[cfg(any(windows, target_os = "macos", test))]
mod owned;
#[cfg(any(windows, test))]
mod procs;
mod registry;
mod startup;
mod tools;
#[cfg(windows)]
mod winos;
mod winutil;

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use clap::{Parser, Subcommand};

use crate::registry::Core;

#[derive(Parser)]
#[command(name = "winseatd", version, about = "Winseat agent daemon: HTTP/JSON and MCP doors")]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
    /// HTTP port (the server binds to 127.0.0.1 only; default 47800). 0 = any free port (see the
    /// ready line). status/watch/owner: the port of the winseatd to ask (default: found).
    #[arg(long, global = true)]
    port: Option<u16>,
    /// Require this token in the X-Winseat-Token header (HTTP door).
    #[arg(long, global = true, conflicts_with_all = ["token_file", "no_token"])]
    token: Option<String>,
    /// Token file: read the token from it, or (missing/empty file) generate one and write it there.
    #[arg(long, global = true, conflicts_with = "no_token")]
    token_file: Option<PathBuf>,
    /// No token at all (old behaviour): any local process can drive the attached apps.
    #[arg(long, global = true)]
    no_token: bool,
    /// Also write {"port","pid","bits","token_file"?} as JSON to this file (atomically) when ready.
    #[arg(long, global = true)]
    ready_file: Option<PathBuf>,
    /// DLL to inject (default: winseat_hook.dll next to winseatd.exe). Must match winseatd's
    /// bitness. Windows only.
    #[arg(long, global = true)]
    dll: Option<PathBuf>,
    /// winseat.exe of the other bitness, used to inject into 32-bit apps from a 64-bit winseatd
    /// (or the reverse). Default: x86\winseat.exe / x64\winseat.exe next to winseatd.exe, or the
    /// sibling cargo target folder. Windows only.
    #[arg(long, global = true)]
    helper: Option<PathBuf>,
    /// Exit when this process exits (e.g. the app that started winseatd crashed).
    #[arg(long, global = true)]
    parent_pid: Option<u32>,
}

/// Exit the whole daemon as soon as `pid` exits (after `on_exit`). Fails if `pid` cannot be
/// opened.
#[cfg(windows)]
fn watch_parent(pid: u32, on_exit: impl FnOnce() + Send + 'static) -> Result<()> {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    let h = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if h.is_null() {
        return Err(anyhow!("--parent-pid {pid}: cannot open that process: {}", std::io::Error::last_os_error()));
    }
    let h = h as usize;
    std::thread::Builder::new().name("parent-watch".into()).spawn(move || {
        let r = unsafe { WaitForSingleObject(h as _, INFINITE) };
        unsafe { CloseHandle(h as _) };
        if r == WAIT_OBJECT_0 {
            eprintln!("winseatd: parent process {pid} exited; exiting");
            on_exit();
            std::process::exit(0);
        }
    })?;
    Ok(())
}

/// Exit the whole daemon (after `on_exit`: stop every seat) as soon as `pid` exits; polled
/// twice a second. Fails if there is no such process.
#[cfg(target_os = "linux")]
fn watch_parent(pid: u32, on_exit: impl FnOnce() + Send + 'static) -> Result<()> {
    if !linux::pid_alive(pid) {
        return Err(anyhow!("--parent-pid {pid}: no such process"));
    }
    std::thread::Builder::new().name("parent-watch".into()).spawn(move || {
        while linux::pid_alive(pid) {
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        eprintln!("winseatd: parent process {pid} exited; exiting");
        on_exit();
        std::process::exit(0);
    })?;
    Ok(())
}

/// Exit the whole daemon as soon as `pid` exits (after `on_exit`); polled twice a second. Fails
/// if there is no such process.
#[cfg(target_os = "macos")]
fn watch_parent(pid: u32, on_exit: impl FnOnce() + Send + 'static) -> Result<()> {
    if !winutil::pid_alive(pid) {
        return Err(anyhow!("--parent-pid {pid}: no such process"));
    }
    std::thread::Builder::new().name("parent-watch".into()).spawn(move || {
        while winutil::pid_alive(pid) {
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        eprintln!("winseatd: parent process {pid} exited; exiting");
        on_exit();
        std::process::exit(0);
    })?;
    Ok(())
}

/// Ctrl+C, Ctrl+Break, console close, logoff, shutdown: release every app (held input up,
/// `mode human`) before the process ends, instead of leaving games in bot mode.
#[cfg(windows)]
fn install_ctrl_handler(core: Arc<Core>) {
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::BOOL;
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    static CORE: OnceLock<Arc<Core>> = OnceLock::new();
    // Runs on a thread of its own; the process ends when it returns (or exits here).
    unsafe extern "system" fn on_ctrl(_kind: u32) -> BOOL {
        if let Some(core) = CORE.get() {
            eprintln!("winseatd: exit requested; releasing the attached apps");
            core.shutdown();
        }
        startup::remove_own_token();
        std::process::exit(0);
    }
    let _ = CORE.set(core);
    if unsafe { SetConsoleCtrlHandler(Some(on_ctrl), 1) } == 0 {
        eprintln!(
            "winseatd: SetConsoleCtrlHandler failed: {} (apps are not released on Ctrl+C)",
            std::io::Error::last_os_error()
        );
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// HTTP/JSON door on 127.0.0.1:<port> (the default).
    Serve,
    /// MCP server over stdio (JSON-RPC 2.0, one message per line). Needs no token.
    Mcp,
    /// Print the attached apps of a running winseatd as a table.
    Status {
        /// Print the raw `status` JSON instead.
        #[arg(long)]
        json: bool,
        /// Colours: auto (terminal only, off with NO_COLOR), always, never.
        #[arg(long, default_value = "auto")]
        color: String,
    },
    /// The status table, refreshed in place until Ctrl+C.
    Watch {
        #[arg(long, default_value_t = 1000)]
        interval_ms: u64,
        /// Colours: auto (terminal only, off with NO_COLOR), always, never.
        #[arg(long, default_value = "auto")]
        color: String,
    },
    /// Who drives an app: agent, auto, or you (the person).
    Owner {
        /// app_id, pid, or part of the window title (must match one app).
        app: String,
        /// agent, auto or you.
        owner: String,
    },
}

/// Run a client subcommand; None for the server ones (`serve`, `mcp`).
fn run_client(cli: &Cli) -> Option<Result<()>> {
    let g = cli::Given {
        port: cli.port,
        token: cli.token.as_deref(),
        token_file: cli.token_file.as_deref(),
        no_token: cli.no_token,
    };
    match &cli.cmd {
        Some(Cmd::Status { json, color }) => Some(cli::use_color(color).and_then(|c| cli::status(&g, *json, c))),
        Some(Cmd::Watch { interval_ms, color }) => Some(
            cli::use_color(color).and_then(|c| cli::watch(&g, std::time::Duration::from_millis(*interval_ms), c)),
        ),
        Some(Cmd::Owner { app, owner }) => Some(cli::owner(&g, app, owner)),
        None | Some(Cmd::Serve) | Some(Cmd::Mcp) => None,
    }
}

/// Token for the HTTP door and the file it lives in (if any). `port` is the bound port.
fn resolve_token(cli: &Cli, port: u16) -> Result<(Option<String>, Option<PathBuf>)> {
    if cli.no_token {
        eprintln!(
            "winseatd: WARNING: --no-token: the HTTP door accepts requests from any local process without a token"
        );
        return Ok((None, None));
    }
    if let Some(t) = &cli.token {
        if t.trim().is_empty() {
            bail!("--token must not be empty (use --no-token to run without one)");
        }
        return Ok((Some(t.clone()), None));
    }
    let path = match &cli.token_file {
        Some(p) => {
            if let Some(t) = startup::read_token_file(p)? {
                return Ok((Some(t), Some(p.clone())));
            }
            p.clone()
        }
        None => startup::default_token_file(port)?,
    };
    let t = startup::generate_token()?;
    startup::write_atomic(&path, format!("{t}\n").as_bytes())?;
    Ok((Some(t), Some(path)))
}

fn serve(cli: &Cli, core: Arc<Core>) -> Result<()> {
    let want = cli.port.unwrap_or(cli::DEFAULT_PORT);
    let listener =
        startup::bind_loopback_exclusive(want).map_err(|e| anyhow!(startup::bind_error_message(want, &e)))?;
    let port = listener.local_addr()?.port();
    core.set_port(port);
    let (token, token_file) = resolve_token(cli, port)?;
    // Our own default token file goes away on a clean exit.
    if cli.token.is_none() && cli.token_file.is_none() {
        if let (Some(p), Some(t)) = (&token_file, &token) {
            startup::remember_own_token(p.clone(), t.clone());
        }
    }
    // Token files of dead daemons pile up: clear them in the background (connects can be slow).
    if let Some(dir) = startup::data_dir() {
        let _ = std::thread::Builder::new()
            .name("stale-tokens".into())
            .spawn(move || startup::remove_stale_tokens(&dir, port));
    }
    let (pid, bits) = (std::process::id(), startup::self_bits());
    if let Some(rf) = &cli.ready_file {
        let json = startup::ready_json(port, pid, bits, token_file.as_deref());
        startup::write_atomic(rf, format!("{json}\n").as_bytes())?;
    }
    {
        let mut out = std::io::stdout().lock();
        writeln!(out, "{}", startup::ready_line(port, pid, bits, token_file.as_deref()))?;
        out.flush()?;
    }
    http::serve(core, listener, token)
}

fn main() -> ExitCode {
    // Parsing starts no thread. Client commands return before any server setup, so Ctrl+C
    // simply ends them (no blocked signals, no Core).
    let cli = Cli::parse();
    if let Some(r) = run_client(&cli) {
        return match r {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("winseatd: {e:#}");
                ExitCode::FAILURE
            }
        };
    }
    // Linux: block the exit signals before any thread exists (threads inherit the mask); one
    // thread then sigwaits for them and stops every seat before exiting.
    #[cfg(target_os = "linux")]
    let signals = match linux::block_exit_signals() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("winseatd: error: {e:#}");
            return ExitCode::FAILURE;
        }
    };
    let core = Arc::new(Core::new(cli.dll.clone()).with_helper(cli.helper.clone()));
    #[cfg(target_os = "linux")]
    {
        if let Err(e) = linux::spawn_signal_thread(signals, core.clone()) {
            eprintln!("winseatd: error: {e:#}");
            return ExitCode::FAILURE;
        }
        linux::check_tools();
    }
    #[cfg(target_os = "macos")]
    macos::check_permissions();
    #[cfg(windows)]
    install_ctrl_handler(core.clone());
    if let Some(pid) = cli.parent_pid {
        let c = core.clone();
        let on_exit = move || {
            c.shutdown();
            startup::remove_own_token();
        };
        if let Err(e) = watch_parent(pid, on_exit) {
            eprintln!("winseatd: error: {e:#}");
            return ExitCode::FAILURE;
        }
    }
    let r = match &cli.cmd {
        Some(Cmd::Mcp) => mcp::run(&core),
        // Serve; the client commands returned above.
        _ => serve(&cli, core.clone()),
    };
    core.shutdown();
    startup::remove_own_token();
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("winseatd: error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
