//! Windows `launch` plumbing: CreateProcessW without activation, and the foreground lock.

use std::ffi::OsString;
use std::os::windows::ffi::OsStrExt;

use anyhow::Result;
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, PROCESS_INFORMATION,
    ResumeThread, STARTF_USESHOWWINDOW, STARTUPINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, LSFW_LOCK, LSFW_UNLOCK, LockSetForegroundWindow, SW_SHOWNOACTIVATE,
};

use crate::error::{Code, coded};
use crate::procs::{LaunchSpec, command_line};

/// LockSetForegroundWindow(LSFW_LOCK) while alive; LSFW_UNLOCK on drop, always.
pub struct ForegroundLock(());

impl ForegroundLock {
    pub fn lock() -> ForegroundLock {
        if unsafe { LockSetForegroundWindow(LSFW_LOCK) } == 0 {
            eprintln!(
                "winseatd: LockSetForegroundWindow(LSFW_LOCK) failed: {} (the app may take focus)",
                std::io::Error::last_os_error()
            );
        }
        ForegroundLock(())
    }
}

impl Drop for ForegroundLock {
    fn drop(&mut self) {
        unsafe { LockSetForegroundWindow(LSFW_UNLOCK) };
    }
}

/// The real foreground window (winseatd is never hooked), 0 if none.
pub fn foreground_window() -> usize {
    unsafe { GetForegroundWindow() as usize }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Our environment with `over` applied (names case-insensitive), as a CreateProcessW block.
fn env_block(over: &[(String, String)]) -> Vec<u16> {
    let mut vars: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(k, _)| !over.iter().any(|(o, _)| k.eq_ignore_ascii_case(o)))
        .collect();
    vars.extend(over.iter().map(|(k, v)| (OsString::from(k), OsString::from(v))));
    vars.sort_by_key(|(k, _)| k.to_string_lossy().to_uppercase());
    let mut block = Vec::new();
    for (k, v) in &vars {
        block.extend(k.encode_wide());
        block.push(u16::from(b'='));
        block.extend(v.encode_wide());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

/// The main thread of a process started suspended (`launch {early: true}`). It is resumed by
/// [`Suspended::resume`] or, whatever happens, on drop: a process is never left frozen.
pub struct Suspended(HANDLE);

// SAFETY: a thread handle is a kernel object reference, usable from any thread.
unsafe impl Send for Suspended {}

impl Suspended {
    pub fn resume(self) {}
}

impl Drop for Suspended {
    fn drop(&mut self) {
        unsafe {
            if ResumeThread(self.0) == u32::MAX {
                eprintln!("winseatd: ResumeThread failed: {}", std::io::Error::last_os_error());
            }
            CloseHandle(self.0);
        }
    }
}

/// Start `spec` without activating it (SW_SHOWNOACTIVATE) and without a console window.
/// Returns the new pid and its creation time (read on the process handle, so it names this very
/// process even if it exits at once).
/// With `suspended`, the main thread does not run until the returned [`Suspended`] is resumed
/// or dropped (early injection: the hook loads before the app's first instruction).
pub fn spawn(spec: &LaunchSpec, suspended: bool) -> Result<(u32, Option<u64>, Option<Suspended>)> {
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_PATH_NOT_FOUND: i32 = 3;
    const ERROR_ELEVATION_REQUIRED: i32 = 740;
    let mut cmd = wide(&command_line(&spec.argv));
    let env = (!spec.env.is_empty()).then(|| env_block(&spec.env));
    let cwd = spec.cwd.as_deref().map(wide);
    let env_ptr: *const core::ffi::c_void = match &env {
        Some(e) => e.as_ptr().cast(),
        None => std::ptr::null(),
    };
    let cwd_ptr: *const u16 = match &cwd {
        Some(c) => c.as_ptr(),
        None => std::ptr::null(),
    };
    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    si.dwFlags = STARTF_USESHOWWINDOW;
    si.wShowWindow = SW_SHOWNOACTIVATE as u16;
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        CreateProcessW(
            std::ptr::null(),
            cmd.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | if suspended { CREATE_SUSPENDED } else { 0 },
            env_ptr,
            cwd_ptr,
            &si,
            &mut pi,
        )
    };
    if ok == 0 {
        let e = std::io::Error::last_os_error();
        let code = match e.raw_os_error() {
            Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => Code::NotFound,
            Some(ERROR_ELEVATION_REQUIRED) => Code::Denied,
            _ => Code::Internal,
        };
        return Err(coded(code, format!("cannot start {:?}: {e}", spec.argv[0])));
    }
    let created = super::close::handle_created(pi.hProcess);
    unsafe { CloseHandle(pi.hProcess) };
    let main = if suspended {
        Some(Suspended(pi.hThread))
    } else {
        unsafe { CloseHandle(pi.hThread) };
        None
    };
    Ok((pi.dwProcessId, created, main))
}
