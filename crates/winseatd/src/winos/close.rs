//! `detach {close: true}` on Windows: WM_CLOSE to the top-level windows of the launched tree,
//! up to 3 s for it to exit, then TerminateProcess on what is left. Only processes of the launch
//! (`owned::LaunchRecord`) are touched, and each one is re-checked by creation time on the very
//! handle used to end it, so a reused pid is never terminated.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    TerminateProcess,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
use winseat_core::win;

use crate::owned::LaunchRecord;
use crate::winutil;

/// How long the app gets to close its windows itself.
const GRACE: Duration = Duration::from_secs(3);
/// How long terminated processes get to disappear.
const KILL_WAIT: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_millis(100);
/// GetExitCodeProcess of a process still running.
const STILL_ACTIVE: u32 = 259;

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

fn open(pid: u32, rights: u32) -> Option<Handle> {
    let h = unsafe { OpenProcess(rights, 0, pid) };
    (!h.is_null()).then_some(Handle(h))
}

/// Creation time (100 ns since 1601) of the process behind `h`.
pub fn handle_created(h: HANDLE) -> Option<u64> {
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    let ok = unsafe { GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user) };
    (ok != 0).then(|| ((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64)
}

fn still_active(h: HANDLE) -> bool {
    let mut code = 0u32;
    unsafe { GetExitCodeProcess(h, &mut code) != 0 && code == STILL_ACTIVE }
}

/// Creation time of `pid` while it is running; None when it is gone or cannot be opened.
pub fn running_created(pid: u32) -> Option<u64> {
    let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    if !still_active(h.0) {
        return None;
    }
    handle_created(h.0)
}

/// Terminate `pid` if, on the handle we end it with, it is still the running process created
/// at `created`. True when it was terminated.
pub fn kill(pid: u32, created: u64) -> bool {
    let Some(h) = open(pid, PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION) else {
        return false;
    };
    if handle_created(h.0) != Some(created) || !still_active(h.0) {
        return false;
    }
    unsafe { TerminateProcess(h.0, 1) != 0 }
}

/// Is any process of `tree` still the same running process?
fn any_alive(tree: &BTreeMap<u32, u64>) -> bool {
    tree.iter().any(|(&pid, &c)| running_created(pid) == Some(c))
}

/// What [`close_tree`] did.
pub struct Closed {
    /// WM_CLOSE messages posted.
    pub windows: usize,
    /// Processes terminated after the grace period.
    pub killed: usize,
    /// Processes of the tree still running that could not be terminated.
    pub left: usize,
}

/// WM_CLOSE to every top-level window of the launched tree, wait up to [`GRACE`] for the
/// processes that had a window to exit, then terminate what is left of the tree (background
/// helpers such as a browser's crash reporter, and children started meanwhile).
pub fn close_tree(rec: &LaunchRecord) -> Closed {
    let tree = rec.alive_tree(&winutil::process_parents(), running_created);
    let mut windows = 0;
    // The processes asked to close: waiting for windowless helpers would always take the full
    // grace period.
    let mut windowed: BTreeMap<u32, u64> = BTreeMap::new();
    for w in win::top_level_windows() {
        if let Some(&c) = tree.get(&w.pid)
            && unsafe { PostMessageW(winutil::as_hwnd(w.hwnd), WM_CLOSE, 0, 0) } != 0
        {
            windows += 1;
            windowed.insert(w.pid, c);
        }
    }
    let waited = if windowed.is_empty() { &tree } else { &windowed };
    let deadline = Instant::now() + GRACE;
    while Instant::now() < deadline && any_alive(waited) {
        std::thread::sleep(POLL);
    }
    let mut rest = tree;
    rest.extend(rec.alive_tree(&winutil::process_parents(), running_created));
    let mut ended: BTreeMap<u32, u64> = BTreeMap::new();
    let mut left = 0;
    for (&pid, &c) in &rest {
        if running_created(pid) != Some(c) {
            continue;
        }
        if kill(pid, c) {
            ended.insert(pid, c);
        } else {
            left += 1;
        }
    }
    // TerminateProcess is asynchronous: give the processes a moment to be gone.
    let deadline = Instant::now() + KILL_WAIT;
    while Instant::now() < deadline && any_alive(&ended) {
        std::thread::sleep(POLL);
    }
    Closed { windows, killed: ended.len(), left }
}
