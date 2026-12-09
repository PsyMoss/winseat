//! One panel per Windows session: a second `winseat-panel` asks the running one to show itself
//! and exits, instead of opening another window and tray icon. Elsewhere every start is the first.

/// Session-local names (`Local\`): another user's panel is not ours.
#[cfg(windows)]
const MUTEX: &str = "Local\\WinseatPanel";
#[cfg(windows)]
const SHOW: &str = "Local\\WinseatPanelShow";

pub enum Start {
    /// No panel was running: keep this one; [`Instance::show_requested`] tells when another
    /// start asked to see it.
    First(Instance),
    /// A panel already runs and was asked to show itself (Windows only).
    #[cfg_attr(not(windows), allow(dead_code))]
    Running,
}

#[cfg(windows)]
pub struct Instance {
    _mutex: Handle,
    show: Handle,
}

#[cfg(windows)]
struct Handle(windows_sys::Win32::Foundation::HANDLE);

// Kernel handles may be used from any thread.
#[cfg(windows)]
unsafe impl Send for Handle {}

#[cfg(windows)]
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
pub fn start() -> Start {
    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows_sys::Win32::System::Threading::{CreateEventW, CreateMutexW, SetEvent};
    let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, wide(MUTEX).as_ptr()) };
    let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    // Auto-reset: one show per request. Created (or opened) by both sides.
    let show = unsafe { CreateEventW(std::ptr::null(), 0, 0, wide(SHOW).as_ptr()) };
    if mutex.is_null() || show.is_null() {
        // Cannot tell: better a second panel than none.
        eprintln!("winseat-panel: single-instance check failed: {}", std::io::Error::last_os_error());
    }
    if !mutex.is_null() && exists {
        if !show.is_null() {
            unsafe { SetEvent(show) };
        }
        drop((Handle(mutex), (!show.is_null()).then(|| Handle(show))));
        return Start::Running;
    }
    Start::First(Instance { _mutex: Handle(mutex), show: Handle(show) })
}

#[cfg(windows)]
impl Instance {
    /// True once per show request from another start (non-blocking).
    pub fn show_requested(&self) -> bool {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        !self.show.0.is_null() && unsafe { WaitForSingleObject(self.show.0, 0) } == WAIT_OBJECT_0
    }
}

#[cfg(not(windows))]
pub struct Instance;

#[cfg(not(windows))]
pub fn start() -> Start {
    Start::First(Instance)
}

#[cfg(not(windows))]
impl Instance {
    pub fn show_requested(&self) -> bool {
        false
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// Two starts in one session: the second is `Running` and the first sees one show request.
    /// Uses the real session-wide names, so it skips itself when a real panel is running.
    #[test]
    fn second_start_shows_the_first() {
        let Start::First(first) = start() else {
            eprintln!("a winseat-panel is running; skipped");
            return;
        };
        assert!(!first.show_requested());
        assert!(matches!(start(), Start::Running));
        assert!(first.show_requested());
        assert!(!first.show_requested(), "one show per request");
        drop(first);
        // The mutex is gone with the first: the next start is first again.
        assert!(matches!(start(), Start::First(_)));
    }
}
