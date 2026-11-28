//! Small helpers: name matching, log isolation, process queries, and Win32 window queries.
//! None of them changes focus, z-order or the window itself.

#[cfg(windows)]
pub use sys::*;

/// The process's real executable (`/proc/<pid>/exe`), if readable.
#[cfg(target_os = "linux")]
pub fn process_exe(pid: u32) -> Option<String> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok().map(|p| p.to_string_lossy().into_owned())
}

/// The process's executable (`proc_pidpath`), if it can be read.
#[cfg(target_os = "macos")]
pub fn process_exe(pid: u32) -> Option<String> {
    // PROC_PIDPATHINFO_MAXSIZE = 4 * MAXPATHLEN.
    const MAX: usize = 4 * 1024;
    unsafe extern "C" {
        fn proc_pidpath(pid: libc::c_int, buffer: *mut libc::c_void, buffersize: u32) -> libc::c_int;
    }
    let pid = libc::c_int::try_from(pid).ok().filter(|p| *p > 0)?;
    let mut buf = vec![0u8; MAX];
    // SAFETY: buf is a writable buffer of MAX bytes.
    let n = unsafe { proc_pidpath(pid, buf.as_mut_ptr().cast(), MAX as u32) };
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Is `pid` alive and ours to signal (same user, or winseatd runs as root)? kill(pid, 0):
/// EPERM means another user's process.
#[cfg(target_os = "macos")]
pub fn same_user(pid: u32) -> bool {
    let Ok(p) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 only checks for existence/permission.
    p > 0 && unsafe { libc::kill(p, 0) } == 0
}

/// Is process `pid` still there? (kill(pid, 0): only ESRCH means gone.)
#[cfg(target_os = "macos")]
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

/// Last path component of a Windows or Unix path.
pub fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Does `query` name the executable at `exe_path`? Case-insensitive. A query containing a path
/// separator is compared with the full path (`/` and `\` are equivalent); otherwise with the
/// file name, where `notepad` also matches `notepad.exe`.
pub fn exe_matches(query: &str, exe_path: &str) -> bool {
    let q = query.trim().trim_matches('"').to_lowercase().replace('/', "\\");
    if q.is_empty() {
        return false;
    }
    let path = exe_path.to_lowercase().replace('/', "\\");
    if q.contains('\\') {
        return path == q;
    }
    let name = file_name(&path);
    name == q || name.strip_suffix(".exe") == Some(q.as_str())
}

/// Wrap `s` in Unicode first-strong isolates (U+2068 … U+2069) for log lines, so a Hebrew/Arabic
/// title cannot reorder the rest of the line. Control characters become spaces (one line per
/// event); the text itself is never reordered.
pub fn isolate(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 6);
    out.push('\u{2068}');
    out.extend(s.chars().map(|c| if c.is_control() { ' ' } else { c }));
    out.push('\u{2069}');
    out
}

#[cfg(windows)]
mod sys {
    use anyhow::{Result, bail};
    use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE, RECT};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowThreadProcessId, IsWindow};

    use crate::error::{Code, coded};

    pub fn as_hwnd(hwnd: usize) -> HWND {
        hwnd as HWND
    }

    /// Does `hwnd` still name a window?
    pub fn is_window(hwnd: usize) -> bool {
        hwnd != 0 && unsafe { IsWindow(as_hwnd(hwnd)) } != 0
    }

    /// Process id owning `hwnd` (0 if the window is gone).
    pub fn window_pid(hwnd: usize) -> u32 {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(as_hwnd(hwnd), &mut pid) };
        pid
    }

    /// Client-area size in pixels (as seen by this process).
    pub fn client_size(hwnd: usize) -> Result<(i32, i32)> {
        if !is_window(hwnd) {
            return Err(coded(Code::NoWindow, format!("window {hwnd:#x} no longer exists")));
        }
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if unsafe { GetClientRect(as_hwnd(hwnd), &mut r) } == 0 {
            bail!("GetClientRect failed for window {hwnd:#x}: {}", std::io::Error::last_os_error());
        }
        Ok((r.right - r.left, r.bottom - r.top))
    }

    /// Full path of the process image, if it can be queried (fails for some elevated processes).
    pub fn process_exe(pid: u32) -> Option<String> {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return None;
            }
            let mut buf = vec![0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
            CloseHandle(h);
            if ok == 0 {
                return None;
            }
            Some(String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]))
        }
    }

    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    // Elevation and module queries for the deny-list: winseat_core::win::Process.

    /// (pid, parent pid) of every process (Toolhelp snapshot); empty on failure.
    pub fn process_parents() -> Vec<(u32, u32)> {
        let h = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if h == INVALID_HANDLE_VALUE || h.is_null() {
            return Vec::new();
        }
        let snap = Handle(h);
        let mut out = Vec::new();
        unsafe {
            let mut pe: PROCESSENTRY32W = std::mem::zeroed();
            pe.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snap.0, &mut pe) != 0;
            while ok {
                out.push((pe.th32ProcessID, pe.th32ParentProcessID));
                ok = Process32NextW(snap.0, &mut pe) != 0;
            }
        }
        out
    }

    /// Command line of `pid` (NtQueryInformationProcess, ProcessCommandLineInformation = 60;
    /// needs only PROCESS_QUERY_LIMITED_INFORMATION). None if it cannot be read.
    pub fn process_cmdline(pid: u32) -> Option<String> {
        const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
        const STATUS_BUFFER_TOO_SMALL: i32 = 0xC000_0023_u32 as i32;
        #[repr(C)]
        struct UnicodeString {
            length: u16,
            _maximum_length: u16,
            buffer: *const u16,
        }
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            return None;
        }
        let h = Handle(h);
        let mut want = 4096usize;
        for _ in 0..3 {
            // u64 cells keep the UNICODE_STRING header aligned.
            let mut buf = vec![0u64; want.div_ceil(8)];
            let size = buf.len() * 8;
            let mut ret = 0u32;
            let st = unsafe { NtQueryInformationProcess(h.0, ProcessCommandLineInformation, buf.as_mut_ptr().cast(), size as u32, &mut ret) };
            if (st == STATUS_INFO_LENGTH_MISMATCH || st == STATUS_BUFFER_TOO_SMALL) && ret as usize > size {
                want = ret as usize;
                continue;
            }
            if st < 0 {
                return None;
            }
            let us = unsafe { &*(buf.as_ptr() as *const UnicodeString) };
            let n = us.length as usize / 2;
            if n == 0 {
                return Some(String::new());
            }
            // The string must lie inside our buffer.
            let (base, start) = (buf.as_ptr() as usize, us.buffer as usize);
            if start < base || start + n * 2 > base + size {
                return None;
            }
            let s = unsafe { std::slice::from_raw_parts(us.buffer, n) };
            return Some(String::from_utf16_lossy(s));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exe_matching() {
        let p = r"C:\Windows\System32\notepad.exe";
        assert!(exe_matches("notepad.exe", p));
        assert!(exe_matches("NOTEPAD.EXE", p));
        assert!(exe_matches("notepad", p));
        assert!(exe_matches(r"c:\windows\system32\Notepad.exe", p));
        assert!(exe_matches("C:/Windows/System32/notepad.exe", p));
        assert!(exe_matches("\"notepad.exe\"", p));
        assert!(!exe_matches("note", p));
        assert!(!exe_matches("pad.exe", p));
        assert!(!exe_matches(r"D:\notepad.exe", p));
        assert!(!exe_matches("", p));
        assert!(exe_matches("מחשבון.exe", r"D:\כלים\מחשבון.EXE"));
        // Unix paths.
        assert!(exe_matches("foot", "/usr/bin/foot"));
        assert!(exe_matches("/usr/bin/foot", "/usr/bin/foot"));
        assert!(!exe_matches("/bin/foot", "/usr/bin/foot"));
    }

    #[test]
    fn isolates() {
        let s = isolate("שלום\nworld 2");
        assert_eq!(s, "\u{2068}שלום world 2\u{2069}");
        assert!(s.starts_with('\u{2068}') && s.ends_with('\u{2069}'));
    }

    #[cfg(windows)]
    #[test]
    fn own_process_queries() {
        let me = std::process::id();
        let p = winseat_core::win::Process::open(me).unwrap();
        let mods = p.modules().unwrap();
        assert!(mods.iter().any(|m| m.eq_ignore_ascii_case("kernel32.dll")), "{mods:?}");
        assert_eq!(p.is_elevated(), Some(winseat_core::win::self_elevated()));
        assert_eq!(p.creation_time().ok(), winseat_core::win::process_creation_time(me));
        assert!(process_exe(me).is_some());
        assert!(process_cmdline(me).is_some_and(|c| !c.is_empty()));
        assert!(process_parents().iter().any(|&(p, _)| p == me));
    }
}
