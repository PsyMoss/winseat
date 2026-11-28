//! Win32 helpers: window enumeration, process handles (bitness, identity, deny-list queries,
//! injection), PE machine type, named pipe client. The pipe client only moves raw text lines
//! (SPEC.md); parsing is up to the caller.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, ERROR_SEM_TIMEOUT, FILETIME,
    HANDLE, HMODULE, HWND, LPARAM,
};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Pipes::{GetNamedPipeServerProcessId, WaitNamedPipeW};
use windows::Win32::System::ProcessStatus::{EnumProcessModulesEx, GetModuleBaseNameW, LIST_MODULES_ALL};
use windows::Win32::System::SystemInformation::{
    IMAGE_FILE_MACHINE, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64,
    IMAGE_FILE_MACHINE_UNKNOWN,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, IsWow64Process2, OpenProcess, OpenProcessToken, PROCESS_CREATE_THREAD,
    PROCESS_NAME_WIN32, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GetWindow, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
};
use windows::core::{BOOL, PCWSTR, PWSTR};
pub use winseat_proto::{legacy_pipe_name, pipe_name};

// ---------------------------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------------------------

/// A visible, unowned top-level window.
#[derive(Debug, Clone)]
pub struct TopWindow {
    pub hwnd: usize,
    pub pid: u32,
    /// Window title decoded from UTF-16 as-is (Hebrew/Arabic/Cyrillic kept in logical order).
    pub title: String,
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: lparam is the &mut Vec<TopWindow> passed by `top_level_windows`, alive for the
    // whole (synchronous) EnumWindows call.
    let out = unsafe { &mut *(lparam.0 as *mut Vec<TopWindow>) };
    unsafe {
        if IsWindowVisible(hwnd).as_bool() && GetWindow(hwnd, GW_OWNER).is_err() {
            let mut buf = [0u16; 512];
            let n = GetWindowTextW(hwnd, &mut buf).max(0) as usize;
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid as *mut u32));
            out.push(TopWindow {
                hwnd: hwnd.0 as usize,
                pid,
                title: String::from_utf16_lossy(&buf[..n.min(buf.len())]),
            });
        }
    }
    BOOL(1) // continue enumeration
}

/// All visible top-level windows that have no owner (titled or not).
pub fn top_level_windows() -> Vec<TopWindow> {
    let mut out: Vec<TopWindow> = Vec::new();
    unsafe {
        // The callback always returns TRUE, so an error here only means "enumeration stopped".
        let _ = EnumWindows(
            Some(enum_proc),
            LPARAM(&mut out as *mut Vec<TopWindow> as isize),
        );
    }
    out
}

/// True if `pid` owns at least one visible top-level window.
pub fn process_has_window(pid: u32) -> bool {
    top_level_windows().iter().any(|w| w.pid == pid)
}

// ---------------------------------------------------------------------------------------------
// Bitness
// ---------------------------------------------------------------------------------------------

/// Is this executable a 64-bit build?
pub const SELF_IS_64: bool = cfg!(target_pointer_width = "64");

pub fn bits(is64: bool) -> u32 {
    if is64 { 64 } else { 32 }
}

/// Rust target triple matching a bitness (for error messages).
pub fn target_for(is64: bool) -> &'static str {
    if is64 { "x86_64-pc-windows-msvc" } else { "i686-pc-windows-msvc" }
}

/// Is process `pid` a 64-bit process? Uses IsWow64Process2.
pub fn process_is_64(pid: u32) -> Result<bool> {
    Process::open_query(pid)?.is_64()
}

/// Is the process behind `h` 64-bit? IsWow64Process2.
fn handle_is_64(h: HANDLE, pid: u32) -> Result<bool> {
    let mut process_machine: IMAGE_FILE_MACHINE = IMAGE_FILE_MACHINE_UNKNOWN;
    let mut native_machine: IMAGE_FILE_MACHINE = IMAGE_FILE_MACHINE_UNKNOWN;
    let r = unsafe { IsWow64Process2(h, &mut process_machine, Some(&mut native_machine as *mut IMAGE_FILE_MACHINE)) };
    r.with_context(|| format!("IsWow64Process2 failed for process {pid}"))?;
    // process_machine != UNKNOWN => WOW64 guest => always 32-bit (x86 or ARM32).
    // Otherwise the process runs natively (or as x64-on-ARM64, also 64-bit).
    Ok(if process_machine != IMAGE_FILE_MACHINE_UNKNOWN {
        false
    } else {
        native_machine == IMAGE_FILE_MACHINE_AMD64 || native_machine == IMAGE_FILE_MACHINE_ARM64
    })
}

/// TokenElevation of the process behind `h` (None if the token cannot be read).
fn handle_elevated(h: HANDLE) -> Option<bool> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(h, TOKEN_QUERY, &mut token).ok()?;
        let mut el = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut len = 0u32;
        let r = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut el as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        let _ = CloseHandle(token);
        r.ok().map(|()| el.TokenIsElevated != 0)
    }
}

/// Does the running process run elevated?
pub fn self_elevated() -> bool {
    // GetCurrentProcess is a pseudo-handle; nothing to close.
    handle_elevated(unsafe { GetCurrentProcess() }).unwrap_or(false)
}

/// Creation time of process `pid` (100 ns units since 1601), None if it cannot be opened.
/// Together with the pid it names one process: Windows reuses pids.
pub fn process_creation_time(pid: u32) -> Option<u64> {
    Process::open_query(pid).ok()?.creation_time().ok()
}

/// An open handle to one process. While it is open the pid cannot be reused, so the deny check,
/// the identity (creation time) and the injection all see the same process.
pub struct Process {
    h: HANDLE,
    pid: u32,
    /// Opened with the rights injection needs (else query only).
    full: bool,
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.h) };
    }
}

impl Process {
    /// Open for the deny check and injection; falls back to query-only rights (enough for the
    /// deny check, which then explains the refusal) when the full rights are refused.
    pub fn open(pid: u32) -> Result<Process> {
        let full = PROCESS_CREATE_THREAD
            | PROCESS_QUERY_INFORMATION
            | PROCESS_QUERY_LIMITED_INFORMATION
            | PROCESS_VM_OPERATION
            | PROCESS_VM_READ
            | PROCESS_VM_WRITE
            | PROCESS_SYNCHRONIZE;
        match unsafe { OpenProcess(full, false, pid) } {
            Ok(h) => Ok(Process { h, pid, full: true }),
            Err(_) => Process::open_query(pid),
        }
    }

    /// Open with PROCESS_QUERY_LIMITED_INFORMATION only.
    pub fn open_query(pid: u32) -> Result<Process> {
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.with_context(|| {
            format!("cannot open process {pid} (does it exist? is it elevated while winseat is not?)")
        })?;
        Ok(Process { h, pid, full: false })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Full path of the process image, if it can be queried.
    pub fn exe_path(&self) -> Option<String> {
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let r = unsafe { QueryFullProcessImageNameW(self.h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) };
        r.ok()?;
        Some(String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]))
    }

    /// Creation time (100 ns units since 1601).
    pub fn creation_time(&self) -> Result<u64> {
        let (mut created, mut exited, mut kernel, mut user) =
            (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let r = unsafe { GetProcessTimes(self.h, &mut created, &mut exited, &mut kernel, &mut user) };
        r.with_context(|| format!("GetProcessTimes failed for process {}", self.pid))?;
        Ok(((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64)
    }

    /// Is it a 64-bit process?
    pub fn is_64(&self) -> Result<bool> {
        handle_is_64(self.h, self.pid)
    }

    /// TokenElevation (None when the token cannot be read).
    pub fn is_elevated(&self) -> Option<bool> {
        handle_elevated(self.h)
    }

    /// File names of the loaded modules (32- and 64-bit). Err = why they cannot be listed
    /// (access denied: protected process; partial copy: a 64-bit target seen from 32-bit).
    pub fn modules(&self) -> std::result::Result<Vec<String>, String> {
        if !self.full {
            return Err("access denied (the process cannot be opened for reading)".into());
        }
        let mut mods: Vec<HMODULE> = vec![HMODULE::default(); 512];
        // The list can grow between calls; a few tries.
        for _ in 0..4 {
            let cb = (mods.len() * std::mem::size_of::<HMODULE>()) as u32;
            let mut needed = 0u32;
            if let Err(e) = unsafe { EnumProcessModulesEx(self.h, mods.as_mut_ptr(), cb, &mut needed, LIST_MODULES_ALL) } {
                return Err(if e.code() == ERROR_ACCESS_DENIED.to_hresult() {
                    "access denied: protected process?".to_string()
                } else {
                    format!("{} (other bitness, or the process is exiting)", e.message())
                });
            }
            let n = needed as usize / std::mem::size_of::<HMODULE>();
            if n > mods.len() {
                mods.resize(n + 32, HMODULE::default());
                continue;
            }
            let mut out = Vec::with_capacity(n);
            for m in &mods[..n] {
                let mut buf = [0u16; 260];
                let len = unsafe { GetModuleBaseNameW(self.h, Some(*m), &mut buf) } as usize;
                if len > 0 {
                    out.push(String::from_utf16_lossy(&buf[..len.min(buf.len())]));
                }
            }
            return Ok(out);
        }
        Err("the module list kept changing".into())
    }

    /// Classic injection: write the DLL path into the target and run LoadLibraryW there on a
    /// remote thread. The caller has already checked that both processes have the same
    /// bitness, so kernel32's LoadLibraryW sits at the same address in the target.
    pub fn inject(&self, dll: &Path) -> Result<()> {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Foundation::WAIT_OBJECT_0;
        use windows::Win32::System::Diagnostics::Debug::WriteProcessMemory;
        use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
        use windows::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAllocEx, VirtualFreeEx,
        };
        use windows::Win32::System::Threading::{CreateRemoteThread, GetExitCodeThread, WaitForSingleObject};
        use windows::core::{s, w};

        let pid = self.pid;
        if !self.full {
            bail!("cannot open process {pid} for injection (access denied)");
        }
        let dll = std::fs::canonicalize(dll)?;
        let mut wide: Vec<u16> = dll.as_os_str().encode_wide().collect();
        // canonicalize adds the \\?\ prefix; LoadLibraryW accepts it, keep it.
        wide.push(0);
        let bytes = wide.len() * 2;
        let process = self.h;
        unsafe {
            let remote = VirtualAllocEx(process, None, bytes, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
            anyhow::ensure!(!remote.is_null(), "VirtualAllocEx failed in process {pid}");
            // Cleared once a remote thread may still read the buffer: freeing it then could
            // turn into a use-after-free inside the target. A leaked path is harmless.
            let mut may_free = true;
            let run = (|| -> anyhow::Result<()> {
                WriteProcessMemory(process, remote, wide.as_ptr().cast(), bytes, None)?;
                let k32 = GetModuleHandleW(w!("kernel32.dll"))?;
                let load = GetProcAddress(k32, s!("LoadLibraryW")).ok_or_else(|| anyhow::anyhow!("no LoadLibraryW"))?;
                let thread = CreateRemoteThread(process, None, 0, Some(std::mem::transmute(load)), Some(remote), 0, None)?;
                may_free = false;
                let waited = WaitForSingleObject(thread, 10_000);
                if waited != WAIT_OBJECT_0 {
                    let _ = CloseHandle(thread);
                    bail!(
                        "LoadLibraryW in process {pid} did not finish within 10 s (wait result {:#x}); \
                         its path buffer is left allocated in the target",
                        waited.0
                    );
                }
                may_free = true;
                let mut code = 0u32;
                let _ = GetExitCodeThread(thread, &mut code);
                let _ = CloseHandle(thread);
                anyhow::ensure!(code != 0, "LoadLibraryW returned NULL in the target (wrong bitness or missing dependency)");
                Ok(())
            })();
            if may_free {
                let _ = VirtualFreeEx(process, remote, 0, MEM_RELEASE);
            }
            run
        }
    }
}

/// Machine field of a PE file's COFF header (0x14c = x86, 0x8664 = x64, ...).
pub fn pe_machine(path: &Path) -> Result<u16> {
    let mut f = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let mut dos = [0u8; 64];
    f.read_exact(&mut dos)
        .with_context(|| format!("{} is too small to be a PE file", path.display()))?;
    if &dos[0..2] != b"MZ" {
        bail!("{} is not a PE file (no MZ header)", path.display());
    }
    let nt_off = u32::from_le_bytes([dos[0x3c], dos[0x3d], dos[0x3e], dos[0x3f]]) as u64;
    f.seek(SeekFrom::Start(nt_off))?;
    let mut nt = [0u8; 6];
    f.read_exact(&mut nt)
        .with_context(|| format!("{} has a truncated PE header", path.display()))?;
    if &nt[0..4] != b"PE\0\0" {
        bail!("{} is not a PE file (no PE signature)", path.display());
    }
    Ok(u16::from_le_bytes([nt[4], nt[5]]))
}

/// Some(true) for 64-bit machines, Some(false) for 32-bit, None if unknown.
pub fn machine_is_64(machine: u16) -> Option<bool> {
    match machine {
        0x014c | 0x01c4 => Some(false), // I386, ARMNT
        0x8664 | 0xaa64 => Some(true),  // AMD64, ARM64
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Pipe
// ---------------------------------------------------------------------------------------------

/// The pipe of a hook already running in `pid`: the current name, else the legacy one.
pub fn live_pipe_name(pid: u32) -> Option<String> {
    [pipe_name(pid), legacy_pipe_name(pid)].into_iter().find(|n| pipe_exists(n))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Wait up to `ms` for a free instance of the pipe. Returns the raw Win32 error on failure.
fn wait_named_pipe(name: &str, ms: u32) -> std::result::Result<(), i32> {
    let w = wide(name);
    let ok = unsafe { WaitNamedPipeW(PCWSTR(w.as_ptr()), ms) }.as_bool();
    if ok {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
    }
}

/// Does the pipe exist? Does not connect to it (WaitNamedPipeW only).
pub fn pipe_exists(name: &str) -> bool {
    match wait_named_pipe(name, 50) {
        Ok(()) => true,
        // Exists, but every instance is busy with another client.
        Err(e) => e == ERROR_SEM_TIMEOUT.0 as i32,
    }
}

/// Poll until the pipe exists or `timeout` passes.
pub fn wait_for_pipe(name: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if pipe_exists(name) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Pid of the process serving the pipe at the other end of `pipe`.
fn pipe_server_pid(pipe: &File) -> Option<u32> {
    let mut pid = 0u32;
    let r = unsafe { GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut pid) };
    r.ok().map(|()| pid)
}

/// Open a client connection to `\\.\pipe\winseat-<pid>`, waiting up to `busy_wait` while every
/// instance is busy. The connection may be kept open and used for many commands. Fails unless
/// the pipe is served by process `pid` itself (another process could have created that name).
pub fn open_pipe(pid: u32, busy_wait: Duration) -> Result<File> {
    let name = live_pipe_name(pid).unwrap_or_else(|| pipe_name(pid));
    let deadline = Instant::now() + busy_wait;
    loop {
        match OpenOptions::new().read(true).write(true).open(&name) {
            Ok(f) => {
                return match pipe_server_pid(&f) {
                    Some(server) if server == pid => Ok(f),
                    // Dropping `f` closes the connection before anything was sent.
                    Some(server) => bail!("{name}: pipe is not served by pid {pid} (served by pid {server})"),
                    None => bail!("{name}: pipe is not served by pid {pid} (server pid unknown)"),
                };
            }
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => {
                if Instant::now() >= deadline {
                    bail!(
                        "{name} stayed busy for {} s (another client connected?)",
                        busy_wait.as_secs()
                    );
                }
                let _ = wait_named_pipe(&name, 500);
            }
            Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32) => bail!(
                "{name} not found: winseat_hook.dll is not injected into pid {pid} \
                 (or failed to start; see %TEMP%\\winseat-{pid}.log)"
            ),
            Err(e) => return Err(e).with_context(|| format!("cannot open {name}")),
        }
    }
}

/// Write one command line (a `\n` is appended). `name` is only used in error messages.
pub fn write_line(pipe: &mut File, name: &str, line: &str) -> Result<()> {
    pipe.write_all(format!("{line}\n").as_bytes())
        .with_context(|| format!("write to {name} failed"))?;
    pipe.flush()?;
    Ok(())
}

/// Read one reply line (without `\n`). The hook sends exactly one line per command, so nothing
/// follows the newline while a single command is outstanding.
pub fn read_reply_line(pipe: &mut File, name: &str) -> Result<String> {
    let mut reply = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        let n = pipe.read(&mut buf).with_context(|| format!("read from {name} failed"))?;
        if n == 0 {
            break; // server closed the pipe
        }
        reply.extend_from_slice(&buf[..n]);
        if let Some(p) = reply.iter().position(|&b| b == b'\n') {
            reply.truncate(p);
            break;
        }
        if reply.len() > 64 * 1024 {
            bail!("reply from {name} is longer than 64 KiB without a newline");
        }
    }
    if reply.is_empty() {
        bail!("{name} closed without a reply");
    }
    Ok(String::from_utf8_lossy(&reply).trim_end_matches('\r').to_string())
}

/// Connect to `\\.\pipe\winseat-<pid>`, send one line, return the one reply line (without `\n`).
pub fn send_line(pid: u32, line: &str) -> Result<String> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line.contains('\n') || line.contains('\r') {
        bail!("a command must be a single line");
    }
    let name = live_pipe_name(pid).unwrap_or_else(|| pipe_name(pid));
    let mut pipe = open_pipe(pid, Duration::from_secs(5))?;
    write_line(&mut pipe, &name, line)?;
    read_reply_line(&mut pipe, &name)
}
