//! winseat.exe — injects winseat_hook.dll into one game process and talks to its pipe.
//!
//! ```text
//! winseat inject --pid <pid> | --title <substring>   [--dll <path>]
//! winseat launch [--dll <path>] [--window-timeout <s>] [--settle-ms <ms>] <exe> [args...]
//! winseat send --pid <pid> <command...>
//! ```
//!
//! `launch` starts the game normally (cwd = the exe's folder), waits for its first visible
//! window plus `--settle-ms` (so wrapper DLLs finish installing their window procs), then
//! injects like `inject --pid`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use winseat_core::win::{self, SELF_IS_64, bits, target_for};
use winseat_core::{deny, resolve_dll};

#[derive(Parser)]
#[command(name = "winseat", version, about = "Inject winseat_hook.dll into a game and drive it over its pipe")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Inject into a running process, chosen by pid or by window title substring.
    Inject {
        /// Target process id.
        #[arg(long, conflicts_with = "title", required_unless_present = "title")]
        pid: Option<u32>,
        /// Case-insensitive substring of a visible top-level window title.
        #[arg(long)]
        title: Option<String>,
        /// DLL to inject (default: winseat_hook.dll next to winseat.exe).
        #[arg(long)]
        dll: Option<PathBuf>,
        /// The process was just created suspended (winseatd `launch {early: true}`): check its
        /// name and elevation only, as its modules cannot be listed yet.
        #[arg(long, requires = "pid")]
        early: bool,
    },
    /// Start a program, wait for its window, inject. Options must come before <exe>.
    Launch {
        /// DLL to inject (default: winseat_hook.dll next to winseat.exe).
        #[arg(long)]
        dll: Option<PathBuf>,
        /// Seconds to wait for the process to show a window.
        #[arg(long, default_value_t = 30)]
        window_timeout: u64,
        /// Extra delay after the window appears, before injecting.
        #[arg(long, default_value_t = 1000)]
        settle_ms: u64,
        /// Program to start. Its folder becomes the working directory.
        exe: PathBuf,
        /// Arguments passed to the program unchanged.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Send one command line to \\.\pipe\winseat-<pid> and print the reply.
    Send {
        /// Target process id.
        #[arg(long)]
        pid: u32,
        /// Command words, joined with spaces (e.g. `move 320 240`, `state`).
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("winseat: error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    match cli.cmd {
        Cmd::Inject { pid, title, dll, early } => {
            let dll = resolve_dll(dll)?;
            let pid = match (pid, title) {
                (Some(pid), _) => pid,
                (None, Some(title)) => find_pid_by_title(&title)?,
                (None, None) => bail!("give --pid or --title"),
            };
            inject(pid, &dll, early)?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Launch { dll, window_timeout, settle_ms, exe, args } => {
            let dll = resolve_dll(dll)?;
            launch(&exe, &args, &dll, Duration::from_secs(window_timeout), Duration::from_millis(settle_ms))?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Send { pid, command } => {
            let reply = win::send_line(pid, &command.join(" "))?;
            println!("{reply}");
            Ok(if reply == "ok" || reply.starts_with("ok ") {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
    }
}

fn find_pid_by_title(substring: &str) -> Result<u32> {
    if substring.to_lowercase().is_empty() {
        bail!("--title must not be empty");
    }
    // Skips our own process and windows mentioning "winseat" (see winseat_core).
    let matches: Vec<win::TopWindow> = winseat_core::windows_matching_title(substring);
    let pids: BTreeSet<u32> = matches.iter().map(|w| w.pid).collect();
    match pids.len() {
        0 => bail!("no visible top-level window title contains {substring:?}"),
        1 => {
            let pid = *pids.iter().next().unwrap();
            let w = matches.iter().find(|w| w.pid == pid).unwrap();
            eprintln!("found window {:#x} {:?} pid={pid}", w.hwnd, w.title);
            Ok(pid)
        }
        _ => {
            let list: Vec<String> = matches
                .iter()
                .map(|w| format!("  pid={} hwnd={:#x} {:?}", w.pid, w.hwnd, w.title))
                .collect();
            bail!(
                "{} processes have a window matching {substring:?}; use --pid:\n{}",
                pids.len(),
                list.join("\n")
            )
        }
    }
}

/// The deny-list check winseatd runs on `attach` (winseat_core::deny), through the same process
/// handle that is used to inject.
fn inject(pid: u32, dll: &Path, early: bool) -> Result<()> {
    let process = win::Process::open(pid)?;
    let checked = if early { deny::check_process_early(&process) } else { deny::check_process(&process) };
    if let Err(r) = checked {
        bail!("pid {pid} denied: {r}");
    }
    winseat_core::check_inject_target(&process)?;
    if let Some(name) = win::live_pipe_name(pid) {
        eprintln!("note: {name} already exists, the DLL is already loaded; not injecting again");
        println!("pipe={name}");
        return Ok(());
    }
    winseat_core::inject_and_wait(&process, dll)?;
    eprintln!("injected {} into pid {pid}", dll.display());
    println!("pipe={}", win::pipe_name(pid));
    Ok(())
}

fn launch(exe: &Path, args: &[String], dll: &Path, window_timeout: Duration, settle: Duration) -> Result<()> {
    // Name check first (as winseatd's launch); the process found later gets the full check.
    if let Some(reason) = deny::launch_reason(&exe.to_string_lossy()) {
        bail!("launch of {} denied: {reason}", exe.display());
    }
    // A path that exists is made absolute and its folder becomes the working directory (games
    // like many games load their data relative to the cwd). A bare name is left to PATH search.
    let mut cmd;
    if exe.is_file() {
        let exe = std::path::absolute(exe)?;
        let machine = win::pe_machine(&exe)?;
        let exe_is64 = win::machine_is_64(machine);
        if let Some(is64) = exe_is64.filter(|&b| b != SELF_IS_64) {
            bail!(
                "{} is {}-bit but this winseat.exe is {}-bit; use the {}-bit build (--target {})",
                exe.display(),
                bits(is64),
                bits(SELF_IS_64),
                bits(is64),
                target_for(is64)
            );
        }
        cmd = Command::new(&exe);
        if let Some(dir) = exe.parent() {
            cmd.current_dir(dir);
        }
    } else {
        cmd = Command::new(exe);
    }
    cmd.args(args);

    let mut child = cmd.spawn().with_context(|| format!("cannot start {}", exe.display()))?;
    let pid = child.id();
    eprintln!("started {} pid={pid}; waiting for its window", exe.display());

    let deadline = Instant::now() + window_timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            bail!(
                "process {pid} exited ({status}) before showing a window; if it is a launcher, \
                 start the game yourself and use `winseat inject --title ...`"
            );
        }
        if win::process_has_window(pid) {
            break;
        }
        if Instant::now() >= deadline {
            bail!(
                "process {pid} showed no window within {} s (left running); use `winseat inject --pid {pid}` later",
                window_timeout.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(settle);
    // `child` is dropped without waiting/killing: the game keeps running after winseat exits.
    inject(pid, dll, false)
}
