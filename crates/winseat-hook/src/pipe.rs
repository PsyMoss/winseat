//! Pipe server: `\\.\pipe\winseat-<pid>`, many clients at once (one thread each), one reply line
//! per command line. Commands from all clients run one at a time (a global lock), so a hold in
//! one client's `click` never interleaves with another client's input.
//!
//! Only the user the game runs as (and SYSTEM) may open the pipe (explicit DACL), never over the
//! network (PIPE_REJECT_REMOTE_CLIENTS), and the first instance must create the name
//! (FILE_FLAG_FIRST_PIPE_INSTANCE): if another process already owns it, that name is not served.

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::{FromRawHandle, RawHandle};
use std::ptr::null_mut;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use winseat_proto::{Mode, Reply};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, GENERIC_ALL, HANDLE};
use windows_sys::Win32::Security::{
    ACL, ACL_REVISION, AddAccessAllowedAce, CreateWellKnownSid, GetLengthSid, GetTokenInformation, InitializeAcl,
    InitializeSecurityDescriptor, PSID, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SECURITY_MAX_SID_SIZE,
    SetSecurityDescriptorDacl, TOKEN_QUERY, TOKEN_USER, TokenUser, WinLocalSystemSid,
};
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_FIRST_PIPE_INSTANCE;
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_REJECT_REMOTE_CLIENTS,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::hooks::guard;
use crate::{commands, state};

const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
/// PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT, local clients only.
const PIPE_MODE: u32 = PIPE_REJECT_REMOTE_CLIENTS;
const ERROR_PIPE_CONNECTED: i32 = 535;
const PIPE_UNLIMITED_INSTANCES: u32 = 255;
const SECURITY_DESCRIPTOR_REVISION: u32 = 1;

/// Security descriptor "full access for the current user and SYSTEM, nobody else" and the
/// buffers it points into (all on the heap, so moving this struct keeps the pointers valid).
struct PipeSecurity {
    _user: Vec<u64>,
    _system: Vec<u64>,
    _acl: Vec<u64>,
    sd: Box<SECURITY_DESCRIPTOR>,
}

impl PipeSecurity {
    fn new() -> Result<PipeSecurity, String> {
        let os = |what: &str| format!("{what} failed: {}", std::io::Error::last_os_error());
        unsafe {
            // The user this process runs as, from its token.
            let mut token: HANDLE = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(os("OpenProcessToken"));
            }
            let mut len = 0u32;
            GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len);
            let mut user = vec![0u64; (len as usize).div_ceil(8).max(8)];
            let ok = GetTokenInformation(token, TokenUser, user.as_mut_ptr().cast(), (user.len() * 8) as u32, &mut len);
            let err = (ok == 0).then(|| os("GetTokenInformation(TokenUser)"));
            CloseHandle(token);
            if let Some(e) = err {
                return Err(e);
            }
            let user_sid: PSID = (*(user.as_ptr() as *const TOKEN_USER)).User.Sid;

            let mut system = vec![0u64; (SECURITY_MAX_SID_SIZE as usize).div_ceil(8)];
            let mut cb = (system.len() * 8) as u32;
            if CreateWellKnownSid(WinLocalSystemSid, null_mut(), system.as_mut_ptr().cast(), &mut cb) == 0 {
                return Err(os("CreateWellKnownSid(LocalSystem)"));
            }
            let system_sid: PSID = system.as_mut_ptr().cast();

            // ACL header + two ACCESS_ALLOWED_ACEs (8 bytes each before the SID), DWORD-aligned.
            let acl_len = (std::mem::size_of::<ACL>() as u32 + 2 * 8 + GetLengthSid(user_sid) + GetLengthSid(system_sid) + 3) & !3;
            let mut acl = vec![0u64; (acl_len as usize).div_ceil(8)];
            let pacl: *mut ACL = acl.as_mut_ptr().cast();
            if InitializeAcl(pacl, acl_len, ACL_REVISION) == 0 {
                return Err(os("InitializeAcl"));
            }
            if AddAccessAllowedAce(pacl, ACL_REVISION, GENERIC_ALL, user_sid) == 0
                || AddAccessAllowedAce(pacl, ACL_REVISION, GENERIC_ALL, system_sid) == 0
            {
                return Err(os("AddAccessAllowedAce"));
            }
            let mut sd: Box<SECURITY_DESCRIPTOR> = Box::new(std::mem::zeroed());
            let psd: *mut SECURITY_DESCRIPTOR = &mut *sd;
            if InitializeSecurityDescriptor(psd.cast(), SECURITY_DESCRIPTOR_REVISION) == 0 {
                return Err(os("InitializeSecurityDescriptor"));
            }
            if SetSecurityDescriptorDacl(psd.cast(), 1, pacl, 0) == 0 {
                return Err(os("SetSecurityDescriptorDacl"));
            }
            Ok(PipeSecurity { _user: user, _system: system, _acl: acl, sd })
        }
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: (&*self.sd as *const SECURITY_DESCRIPTOR).cast_mut().cast(),
            bInheritHandle: 0,
        }
    }
}

/// Serializes command execution across all connected clients.
static EXEC: Mutex<()> = Mutex::new(());

/// Clients connected right now, on both pipe names.
static CLIENTS: AtomicUsize = AtomicUsize::new(0);

/// How many pipe clients are connected (the one asking included).
pub fn clients() -> usize {
    CLIENTS.load(Ordering::Acquire)
}

/// How held keys and buttons are let go when the last client leaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Release {
    Nothing,
    /// Key/button ups to the app (the window proc lets virtual messages through).
    Post,
    /// Virtual state only: the window proc would drop the ups (human mode, detached).
    Forget,
}

/// What to do after a client left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Gone {
    release: Release,
    /// Switch to this mode.
    mode: Option<Mode>,
    /// Run the deferred `detach`.
    detach: bool,
}

const STAY: Gone = Gone { release: Release::Nothing, mode: None, detach: false };

/// A client left and `remaining` are still connected. The last one gone (killed, crashed, or
/// closed without `detach`) hands the app back to the person: held keys and buttons are let go
/// (posted when `can_post`, else only cleared), the mode becomes human, and a `detach` deferred
/// while others were connected is done now.
fn on_client_gone(remaining: usize, mode: Mode, holds: bool, can_post: bool, detach_pending: bool) -> Gone {
    if remaining > 0 {
        return STAY;
    }
    let release = match (holds, can_post) {
        (false, _) => Release::Nothing,
        (true, true) => Release::Post,
        (true, false) => Release::Forget,
    };
    Gone { release, mode: (mode != Mode::Human).then_some(Mode::Human), detach: detach_pending }
}

/// After a client thread ends: if nobody is left, release what the bot holds, switch to human
/// mode and finish a deferred detach. Without one the hook stays loaded and the window
/// subclassed (only the mode changes).
fn client_gone() {
    let _exec = EXEC.lock().unwrap_or_else(|e| e.into_inner());
    // Counted again under the lock: a new client may have connected meanwhile.
    let g = {
        let s = state::lock();
        on_client_gone(clients(), s.mode, s.holds_any(), s.is_bot(), s.detach_pending)
    };
    if g == STAY {
        return;
    }
    // Ups first, while still in bot mode, so the app sees them.
    let (keys, buttons) = match g.release {
        Release::Nothing => (0, 0),
        Release::Post => commands::release_all(),
        Release::Forget => commands::forget_held(),
    };
    if let Some(m) = g.mode {
        state::update(|s| s.set_mode(m));
    }
    if g.detach {
        commands::detach_now();
    }
    log::info!(
        "pipe: last client gone; human mode{} (released {keys} key(s), {buttons} button(s))",
        if g.detach { ", deferred detach done" } else { "" }
    );
}

/// Serves the current pipe name and the pre-rename `vinput-<pid>` one (for old clients).
pub fn spawn() {
    let pid = std::process::id();
    for name in [winseat_proto::pipe_name(pid), winseat_proto::legacy_pipe_name(pid)] {
        let r = std::thread::Builder::new()
            .name("winseat-pipe".into())
            .spawn(move || guard(|| (), || server_loop(&name)));
        if let Err(e) = r {
            log::error!("pipe: cannot start thread: {e}");
        }
    }
}

fn server_loop(name: &str) {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let security = match PipeSecurity::new() {
        Ok(s) => s,
        Err(e) => {
            // Never fall back to the default DACL (it lets other users read the pipe).
            log::error!("pipe: not serving {name}: cannot build its security descriptor: {e}");
            return;
        }
    };
    let sa = security.attributes();
    log::info!("pipe: serving {name}");
    let mut next_id: u64 = 1;
    // The first instance must create the name; later ones join it.
    let mut first = true;
    loop {
        let open_mode = PIPE_ACCESS_DUPLEX | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
        let h = unsafe {
            CreateNamedPipeW(wide.as_ptr(), open_mode, PIPE_MODE, PIPE_UNLIMITED_INSTANCES, 4096, 4096, 0, &sa)
        };
        if h.is_null() || h as isize == -1 {
            let e = std::io::Error::last_os_error();
            if first && e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) {
                log::error!("pipe: {name} already exists (owned by another process or hook); not serving it");
                return;
            }
            log::error!("pipe: CreateNamedPipeW failed: {e}");
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        first = false;
        let connected = unsafe { ConnectNamedPipe(h, null_mut()) } != 0
            || std::io::Error::last_os_error().raw_os_error() == Some(ERROR_PIPE_CONNECTED);
        if !connected {
            unsafe { CloseHandle(h) };
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        // File takes ownership of the handle and closes it on drop.
        let file = unsafe { File::from_raw_handle(h as RawHandle) };
        let id = next_id;
        next_id += 1;
        // Who is driving us: the client's pid and program, for the record.
        let client = client_identity(h as usize);
        log::info!("pipe: client {id} connected: {client}");
        CLIENTS.fetch_add(1, Ordering::AcqRel);
        let r = std::thread::Builder::new()
            .name(format!("winseat-client-{id}"))
            .spawn(move || {
                guard(|| (), || serve(&file));
                drop(file);
                let remaining = CLIENTS.fetch_sub(1, Ordering::AcqRel).saturating_sub(1);
                log::info!("pipe: client {id} disconnected ({remaining} still connected)");
                guard(|| (), client_gone);
            });
        if let Err(e) = r {
            CLIENTS.fetch_sub(1, Ordering::AcqRel);
            log::error!("pipe: cannot start client thread: {e}");
        }
    }
}

fn serve(file: &File) {
    let mut reader = BufReader::new(file);
    let mut writer = file;
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let reply = {
            // A panic inside a command is caught by guard, so the lock is never poisoned in
            // practice; recover anyway rather than wedging every client.
            let _exec = EXEC.lock().unwrap_or_else(|e| e.into_inner());
            guard(|| Reply::err("internal error"), || commands::handle_line(&line))
        };
        let out = format!("{reply}\n");
        if writer.write_all(out.as_bytes()).is_err() || writer.flush().is_err() {
            return;
        }
    }
}

/// "pid=<n> exe=<path>" of the process on the other end of the pipe (best effort).
fn client_identity(h: usize) -> String {
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    let mut pid = 0u32;
    if unsafe { GetNamedPipeClientProcessId(h as _, &mut pid) } == 0 {
        return "pid=? exe=?".into();
    }
    let exe = unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if p.is_null() {
            None
        } else {
            let mut buf = vec![0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len);
            CloseHandle(p);
            (ok != 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
        }
    };
    format!("pid={pid} exe={}", exe.as_deref().unwrap_or("?"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_client_gone_hands_back() {
        let gone = |remaining, mode| on_client_gone(remaining, mode, false, true, false);
        // Nobody left: human, unless it already is.
        assert_eq!(gone(0, Mode::Bot).mode, Some(Mode::Human));
        assert_eq!(gone(0, Mode::Auto).mode, Some(Mode::Human));
        assert_eq!(gone(0, Mode::Human), STAY);
        // Another client still drives the app: nothing changes.
        assert_eq!(gone(1, Mode::Bot), STAY);
        assert_eq!(gone(3, Mode::Auto), STAY);
        assert_eq!(on_client_gone(2, Mode::Bot, true, true, true), STAY);
    }

    #[test]
    fn last_client_gone_releases_held_keys() {
        // Bot mode: ups posted, then human.
        let g = on_client_gone(0, Mode::Bot, true, true, false);
        assert_eq!(g, Gone { release: Release::Post, mode: Some(Mode::Human), detach: false });
        // Already human (the window proc drops virtual messages): cleared, mode unchanged.
        let g = on_client_gone(0, Mode::Human, true, false, false);
        assert_eq!(g, Gone { release: Release::Forget, mode: None, detach: false });
        // Auto while the person has the app: cleared only.
        assert_eq!(on_client_gone(0, Mode::Auto, true, false, false).release, Release::Forget);
        // Nothing held: nothing to release.
        assert_eq!(on_client_gone(0, Mode::Bot, false, true, false).release, Release::Nothing);
    }

    #[test]
    fn last_client_gone_finishes_a_deferred_detach() {
        let g = on_client_gone(0, Mode::Bot, true, true, true);
        assert_eq!(g, Gone { release: Release::Post, mode: Some(Mode::Human), detach: true });
        let g = on_client_gone(0, Mode::Human, false, false, true);
        assert_eq!(g, Gone { release: Release::Nothing, mode: None, detach: true });
        // Others still connected: it keeps waiting.
        assert!(!on_client_gone(1, Mode::Human, false, false, true).detach);
    }
}
