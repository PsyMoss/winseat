//! HTTP door startup: exclusive loopback listener, token, ready line and ready file.
//! `token_file=` in the ready line is always last: the path runs to the end of the line.
//!
//! Windows binds its own socket with `SO_EXCLUSIVEADDRUSE`: std's bind leaves the port open to
//! hijacking by a socket that sets `SO_REUSEADDR`. On Linux std's bind is already exclusive
//! (sharing needs `SO_REUSEPORT` on both sockets, which we never set).

use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

/// 32 or 64: pointer width of this winseatd build.
pub fn self_bits() -> u32 {
    if cfg!(target_pointer_width = "64") { 64 } else { 32 }
}

/// `winseatd ready ...` — exactly one line, printed on stdout once the listener is bound.
pub fn ready_line(port: u16, pid: u32, bits: u32, token_file: Option<&Path>) -> String {
    let mut s = format!("winseatd ready http://127.0.0.1:{port} pid={pid} bits={bits}");
    if let Some(p) = token_file {
        s.push_str(" token_file=");
        s.push_str(&p.display().to_string());
    }
    s
}

/// Contents of `--ready-file`: `{"port","pid","bits","token_file"?}`.
pub fn ready_json(port: u16, pid: u32, bits: u32, token_file: Option<&Path>) -> Value {
    let mut v = json!({ "port": port, "pid": pid, "bits": bits });
    if let Some(p) = token_file {
        v["token_file"] = json!(p.display().to_string());
    }
    v
}

/// `create_dir_all`, owner-only (0700) on Unix.
pub fn create_private_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
            .with_context(|| format!("cannot create {}", dir.display()))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))
    }
}

/// Write `data` via a temp file + rename, so readers never see half a file. 0600 on Unix.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        create_private_dir(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp-{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let _ = std::fs::remove_file(&tmp);
    {
        use std::io::Write;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        // Owner-only from the first byte (token files): no window where others could read it.
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let mut f = o.open(&tmp).with_context(|| format!("cannot create {}", tmp.display()))?;
        if let Err(e) = f.write_all(data) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e).with_context(|| format!("cannot write {}", tmp.display()));
        }
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("cannot rename {} to {}", tmp.display(), path.display()));
    }
    Ok(())
}

/// `%LOCALAPPDATA%\Winseat` (token files, deny.txt).
#[cfg(windows)]
pub fn data_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).map(|v| PathBuf::from(v).join("Winseat"))
}

/// `$XDG_STATE_HOME/winseat`, else `~/.local/state/winseat` (token files, deny.txt).
#[cfg(not(windows))]
pub fn data_dir() -> Option<PathBuf> {
    let nonempty = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    match nonempty("XDG_STATE_HOME").filter(|p| p.is_absolute()) {
        Some(state) => Some(state.join("winseat")),
        None => nonempty("HOME").map(|h| h.join(".local").join("state").join("winseat")),
    }
}

/// Default token file for a port: `<data dir>/token-<port>.txt`.
pub fn default_token_file(port: u16) -> Result<PathBuf> {
    match data_dir() {
        Some(d) => Ok(d.join(format!("token-{port}.txt"))),
        #[cfg(windows)]
        None => bail!("LOCALAPPDATA is not set; pass --token, --token-file or --no-token"),
        #[cfg(not(windows))]
        None => bail!("neither XDG_STATE_HOME nor HOME is set; pass --token, --token-file or --no-token"),
    }
}

/// A token file younger than this is never removed (its daemon may still be starting).
pub const STALE_AFTER: Duration = Duration::from_secs(600);
/// Windows retries a refused loopback connect for about 2 s before it reports the refusal.
const STALE_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

/// Names of the token files to remove: `token-<port>.txt` (exact form), not `own_port`, older
/// than [`STALE_AFTER`], and `refused(port)` (nothing listens there).
pub fn stale_tokens(files: &[(String, Duration)], own_port: u16, refused: impl Fn(u16) -> bool) -> Vec<String> {
    files
        .iter()
        .filter(|(name, age)| {
            let Some(port) = crate::cli::port_of_token_file(name) else { return false };
            *name == format!("token-{port}.txt") && port != own_port && *age >= STALE_AFTER && refused(port)
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// True only when a connect to 127.0.0.1:`port` is refused; a timeout or any other error is false.
pub fn port_refused(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    matches!(TcpStream::connect_timeout(&addr, STALE_CONNECT_TIMEOUT), Err(e) if e.kind() == io::ErrorKind::ConnectionRefused)
}

/// Remove the token files of dead daemons from `dir` (the default token folder), see
/// [`stale_tokens`]. Errors are ignored.
pub fn remove_stale_tokens(dir: &Path, own_port: u16) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let now = SystemTime::now();
    let files: Vec<(String, Duration)> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let m = e.metadata().ok().filter(|m| m.is_file())?;
            // A time in the future counts as young.
            Some((name, now.duration_since(m.modified().ok()?).unwrap_or_default()))
        })
        .collect();
    for name in stale_tokens(&files, own_port, port_refused) {
        let _ = std::fs::remove_file(dir.join(&name));
    }
}

/// This daemon's default token file and the token it wrote there, removed on a clean exit.
static OWN_TOKEN: OnceLock<(PathBuf, String)> = OnceLock::new();

pub fn remember_own_token(path: PathBuf, token: String) {
    let _ = OWN_TOKEN.set((path, token));
}

/// Remove this daemon's default token file (if it wrote one and it still holds our token).
/// Errors are ignored.
pub fn remove_own_token() {
    if let Some((p, t)) = OWN_TOKEN.get() {
        remove_token_if_ours(p, t);
    }
}

/// Remove `path` only while it still holds `token`: a winseatd restarted on the same port may
/// have written its own token there. True when removed.
pub fn remove_token_if_ours(path: &Path, token: &str) -> bool {
    match read_token_file(path) {
        Ok(Some(t)) if t == token => std::fs::remove_file(path).is_ok(),
        _ => false,
    }
}

/// 32 random bytes from the system RNG (BCryptGenRandom), as 64 lowercase hex characters.
#[cfg(windows)]
pub fn generate_token() -> Result<String> {
    use windows_sys::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    let mut buf = [0u8; 32];
    // SAFETY: buf is a valid writable buffer of the given length; no algorithm handle is needed
    // with BCRYPT_USE_SYSTEM_PREFERRED_RNG.
    let status = unsafe {
        BCryptGenRandom(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG)
    };
    if status < 0 {
        bail!("BCryptGenRandom failed (NTSTATUS {:#010x})", status as u32);
    }
    Ok(hex(&buf))
}

/// 32 random bytes from the kernel RNG (/dev/urandom), as 64 lowercase hex characters.
#[cfg(not(windows))]
pub fn generate_token() -> Result<String> {
    use std::io::Read;
    let mut buf = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .context("cannot read /dev/urandom")?;
    Ok(hex(&buf))
}

pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(DIGITS[(b >> 4) as usize] as char);
        s.push(DIGITS[(b & 15) as usize] as char);
    }
    s
}

/// Read a token file: the first non-empty line, trimmed. None when the file is missing or empty.
pub fn read_token_file(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(s.lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_string)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("cannot read token file {}", path.display())),
    }
}

/// TCP listener on 127.0.0.1:`port` (0 = any free port) with `SO_EXCLUSIVEADDRUSE` and without
/// `SO_REUSEADDR`. A busy port is an error (`WSAEADDRINUSE` / `WSAEACCES`).
#[cfg(windows)]
pub fn bind_loopback_exclusive(port: u16) -> io::Result<TcpListener> {
    use std::os::windows::io::FromRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        AF_INET, INVALID_SOCKET, IPPROTO_TCP, SO_EXCLUSIVEADDRUSE, SOCK_STREAM, SOCKADDR, SOCKADDR_IN, SOCKET,
        SOL_SOCKET, WSA_FLAG_NO_HANDLE_INHERIT, WSA_FLAG_OVERLAPPED, WSADATA, WSAGetLastError, WSASocketW,
        WSAStartup, bind, closesocket, listen, setsockopt,
    };

    unsafe fn fail(s: SOCKET) -> io::Error {
        // SAFETY (caller): s is a socket we created and still own.
        unsafe {
            let e = io::Error::from_raw_os_error(WSAGetLastError());
            closesocket(s);
            e
        }
    }

    // SAFETY: plain WinSock calls on a socket we own; every pointer refers to a live local.
    unsafe {
        // Reference-counted; std's own lazy WSAStartup is independent of this one.
        let mut wsa: WSADATA = std::mem::zeroed();
        let r = WSAStartup(0x0202, &mut wsa);
        if r != 0 {
            return Err(io::Error::from_raw_os_error(r));
        }
        let s = WSASocketW(
            AF_INET as i32,
            SOCK_STREAM,
            IPPROTO_TCP,
            std::ptr::null(),
            0,
            WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT,
        );
        if s == INVALID_SOCKET {
            return Err(io::Error::from_raw_os_error(WSAGetLastError()));
        }
        let one: i32 = 1;
        if setsockopt(s, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, (&one as *const i32).cast::<u8>(), 4) != 0 {
            return Err(fail(s));
        }
        let mut addr: SOCKADDR_IN = std::mem::zeroed();
        addr.sin_family = AF_INET;
        addr.sin_port = port.to_be();
        addr.sin_addr.S_un.S_addr = u32::from_ne_bytes([127, 0, 0, 1]);
        if bind(s, (&addr as *const SOCKADDR_IN).cast::<SOCKADDR>(), std::mem::size_of::<SOCKADDR_IN>() as i32) != 0 {
            return Err(fail(s));
        }
        if listen(s, 128) != 0 {
            return Err(fail(s));
        }
        Ok(TcpListener::from_raw_socket(s as std::os::windows::io::RawSocket))
    }
}

/// TCP listener on 127.0.0.1:`port` (0 = any free port). A port with a live listener is an error
/// (`EADDRINUSE`); see the module docs for why std's `SO_REUSEADDR` does not allow sharing it.
#[cfg(not(windows))]
pub fn bind_loopback_exclusive(port: u16) -> io::Result<TcpListener> {
    TcpListener::bind(("127.0.0.1", port))
}

/// Human message for a failed bind.
pub fn bind_error_message(port: u16, e: &io::Error) -> String {
    // WSAEADDRINUSE = 10048, WSAEACCES = 10013 (port excluded/reserved or held exclusively).
    let busy = matches!(e.raw_os_error(), Some(10048) | Some(10013)) && cfg!(windows)
        || e.kind() == io::ErrorKind::AddrInUse;
    if busy {
        format!(
            "cannot listen on 127.0.0.1:{port}: the port is already in use or reserved ({e}); \
             another winseatd may be running — pick another --port, or --port 0 for a free one"
        )
    } else {
        format!("cannot listen on 127.0.0.1:{port}: {e}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A token we generate: 64 lowercase hex characters.
    fn is_generated_token(t: &str) -> bool {
        t.len() == 64 && t.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }

    #[test]
    fn ready_line_format() {
        assert_eq!(ready_line(51234, 42, 32, None), "winseatd ready http://127.0.0.1:51234 pid=42 bits=32");
        let p = PathBuf::from(r"C:\Users\Jo Doe\AppData\Local\Winseat\token-51234.txt");
        let l = ready_line(51234, 42, 64, Some(&p));
        assert_eq!(
            l,
            r"winseatd ready http://127.0.0.1:51234 pid=42 bits=64 token_file=C:\Users\Jo Doe\AppData\Local\Winseat\token-51234.txt"
        );
        assert!(!l.contains('\n'));
        // token_file is last and runs to the end of the line.
        assert_eq!(l.split_once(" token_file=").unwrap().1, p.display().to_string());
        let j = ready_json(51234, 42, 64, Some(&p));
        assert_eq!(j["port"], 51234);
        assert_eq!(j["pid"], 42);
        assert_eq!(j["bits"], 64);
        assert_eq!(j["token_file"], p.display().to_string());
        assert!(ready_json(1, 2, 32, None).get("token_file").is_none());
    }

    #[test]
    fn token_format() {
        let a = generate_token().unwrap();
        let b = generate_token().unwrap();
        assert!(is_generated_token(&a), "{a}");
        assert!(is_generated_token(&b), "{b}");
        assert_ne!(a, b);
        assert_eq!(hex(&[0x00, 0xab, 0x7f]), "00ab7f");
        assert!(!is_generated_token("ABC"));
        assert!(!is_generated_token(&"G".repeat(64)));
    }

    #[test]
    fn exclusive_bind_and_busy_port() {
        let a = bind_loopback_exclusive(0).unwrap();
        let port = a.local_addr().unwrap().port();
        assert_ne!(port, 0);
        assert!(a.local_addr().unwrap().ip().is_loopback());
        let e = bind_loopback_exclusive(port).unwrap_err();
        assert!(bind_error_message(port, &e).contains("already in use"), "{e}");
        // A plain std bind (what tiny_http::Server::http does) must fail too.
        assert!(std::net::TcpListener::bind(("127.0.0.1", port)).is_err());
    }

    #[test]
    fn stale_token_choice() {
        let old = STALE_AFTER + Duration::from_secs(1);
        let f = |name: &str, age: Duration| (name.to_string(), age);
        let files = [
            f("token-51000.txt", old),                           // refused: removed
            f("token-52000.txt", old),                           // listening: kept
            f("token-53000.txt", Duration::from_secs(60)),       // young: kept
            f("token-47800.txt", old),                           // own port: kept
            f("token-0.txt", old),                               // bad port
            f("token-054000.txt", old),                          // not the exact form
            f("token-x.txt", old),
            f("token-55000.txt.tmp-12", old),
            f("deny.txt", old),
            f("panel.json", old),
        ];
        let refused = |p: u16| p != 52000;
        assert_eq!(stale_tokens(&files, 47800, refused), vec!["token-51000.txt".to_string()]);
        // Exactly STALE_AFTER old counts as stale.
        assert_eq!(stale_tokens(&[f("token-1.txt", STALE_AFTER)], 2, |_| true), vec!["token-1.txt".to_string()]);
        // Nothing refused (timeouts, errors): nothing removed.
        assert!(stale_tokens(&files, 47800, |_| false).is_empty());
        // A port with a listener is never "refused".
        let l = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        assert!(!port_refused(l.local_addr().unwrap().port()));
    }

    #[test]
    fn atomic_write_and_token_read() {
        let dir = std::env::temp_dir().join(format!("winseatd-test-{}", std::process::id()));
        let f = dir.join("sub").join("token.txt");
        write_atomic(&f, b"\n  abc  \nzzz\n").unwrap();
        assert_eq!(read_token_file(&f).unwrap().as_deref(), Some("abc"));
        write_atomic(&f, b"def").unwrap();
        assert_eq!(read_token_file(&f).unwrap().as_deref(), Some("def"));
        assert_eq!(read_token_file(&dir.join("missing.txt")).unwrap(), None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn own_token_file_removed_only_while_ours() {
        let dir = std::env::temp_dir().join(format!("winseatd-test-own-{}", std::process::id()));
        let f = dir.join("token-47800.txt");
        write_atomic(&f, b"mine\n").unwrap();
        // A restarted winseatd on the same port wrote its own token: kept.
        write_atomic(&f, b"theirs\n").unwrap();
        assert!(!remove_token_if_ours(&f, "mine"));
        assert_eq!(read_token_file(&f).unwrap().as_deref(), Some("theirs"));
        // Still ours: removed.
        assert!(remove_token_if_ours(&f, "theirs"));
        assert!(!f.exists());
        // Already gone: nothing to do.
        assert!(!remove_token_if_ours(&f, "theirs"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
