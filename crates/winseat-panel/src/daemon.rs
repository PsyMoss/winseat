//! Finding a running winseatd and calling it: the same std-only HTTP/1.1 client and discovery as
//! `winseatd status` (crates/winseatd/src/cli.rs), copied here so the MIT panel does not depend
//! on the AGPL daemon crate. Also the panel's own `panel.json` (window position).
//!
//! Discovery: an explicit `--port` / `--token-file` is the only candidate; otherwise port 47800,
//! then the ports of the other `token-<port>.txt` files in the token folder, newest first. Each
//! scanned port gets only its own token file; a typed `--token` goes only to a typed `--port`.
//! The panel asks every candidate and shows the apps of all that answer ([`find_all`], [`merge`]).

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

pub const DEFAULT_PORT: u16 = 47800;
pub const TOKEN_HEADER: &str = "X-Winseat-Token";
/// A local port either answers at once or nothing listens there.
const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
/// `status` never waits behind input calls; a panel should not hang on a stuck daemon.
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
pub const NOT_RUNNING: &str = "no running winseatd found; start it with `winseatd serve`";
/// Start of the error [`post`] returns when the daemon refuses the token (HTTP 401).
pub const UNAUTHORIZED: &str = "unauthorized: ";

/// A daemon answered but refused the token: running, just not reachable with that token file.
pub fn rejected_token(port: u16) -> String {
    format!("winseatd on 127.0.0.1:{port} rejected the token (stale token file?)")
}

/// A running winseatd.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Daemon {
    pub port: u16,
    pub token: Option<String>,
}

/// How to reach the daemon, from the command line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Given {
    pub port: Option<u16>,
    pub token: Option<String>,
    pub token_file: Option<PathBuf>,
}

// ---------------------------------------------------------------------------------------------
// HTTP

fn request(d: &Daemon, tool: &str, args: &Value) -> Vec<u8> {
    let body = args.to_string();
    let mut head = format!(
        "POST /v1/{tool} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        d.port,
        body.len()
    );
    if let Some(t) = &d.token {
        head.push_str(&format!("{TOKEN_HEADER}: {t}\r\n"));
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    out.extend_from_slice(body.as_bytes());
    out
}

/// Status code and JSON body of a whole HTTP/1.1 reply (the server closes after one reply).
pub fn parse_reply(raw: &[u8]) -> Result<(u16, Value), String> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("incomplete HTTP reply")?;
    let head = String::from_utf8_lossy(&raw[..end]);
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|_| head.starts_with("HTTP/1."))
        .ok_or("bad HTTP status line")?;
    let body = serde_json::from_slice(&raw[end + 4..]).map_err(|e| format!("reply is not JSON: {e}"))?;
    Ok((status, body))
}

fn exchange(d: &Daemon, tool: &str, args: &Value) -> io::Result<Vec<u8>> {
    let addr = SocketAddr::from(([127, 0, 0, 1], d.port));
    let mut s = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)?;
    s.set_read_timeout(Some(REPLY_TIMEOUT))?;
    s.set_write_timeout(Some(REPLY_TIMEOUT))?;
    s.write_all(&request(d, tool, args))?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw)?;
    Ok(raw)
}

/// Call `tool` on the daemon; `{ok:false}` replies become errors `code: message` (HTTP 401
/// always as `unauthorized: ...`, see [`UNAUTHORIZED`]).
pub fn post(d: &Daemon, tool: &str, args: &Value) -> Result<Value, String> {
    let raw = exchange(d, tool, args).map_err(|e| e.to_string())?;
    let (status, body) = parse_reply(&raw)?;
    if body["ok"] == true {
        return Ok(body);
    }
    let code = match body["code"].as_str() {
        _ if status == 401 => "unauthorized".to_string(),
        Some(c) => c.to_string(),
        None => format!("HTTP {status}"),
    };
    Err(format!("{}: {}", clean(&code), clean(body["error"].as_str().unwrap_or("request failed"))))
}

pub fn status(d: &Daemon) -> Result<Value, String> {
    post(d, "status", &json!({}))
}

/// Server-supplied text: control characters (C0, DEL, C1) removed. Slint text is not a
/// terminal, but a window title or an error should not carry them into the panel either.
pub fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

// ---------------------------------------------------------------------------------------------
// Finding the daemon

/// `%LOCALAPPDATA%\Winseat` (token files, panel.json).
#[cfg(windows)]
pub fn data_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).map(|v| PathBuf::from(v).join("Winseat"))
}

/// `$XDG_STATE_HOME/winseat`, else `~/.local/state/winseat`.
#[cfg(not(windows))]
pub fn data_dir() -> Option<PathBuf> {
    let nonempty = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    match nonempty("XDG_STATE_HOME").filter(|p| p.is_absolute()) {
        Some(state) => Some(state.join("winseat")),
        None => nonempty("HOME").map(|h| h.join(".local").join("state").join("winseat")),
    }
}

/// First non-empty line of a token file; `None` when the file does not exist.
pub fn read_token_file(path: &Path) -> io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(s.lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_string)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// `token-<port>.txt` → port.
pub fn port_of_token_file(name: &str) -> Option<u16> {
    name.strip_prefix("token-")?.strip_suffix(".txt")?.parse().ok().filter(|p| *p != 0)
}

/// Ports to try, in order. An explicit `--port` (or the port in a `--token-file` name, else
/// 47800 with `--token-file`) is the only one; otherwise 47800 first, then the ports of the
/// token files found (`(port, modified)`), newest first.
pub fn ports_to_try(port: Option<u16>, token_file: Option<&Path>, files: &[(u16, SystemTime)]) -> Vec<u16> {
    if let Some(p) = port {
        return vec![p];
    }
    if let Some(f) = token_file {
        let named = f.file_name().and_then(|n| n.to_str()).and_then(port_of_token_file);
        return vec![named.unwrap_or(DEFAULT_PORT)];
    }
    let mut rest: Vec<(u16, SystemTime)> = files.to_vec();
    rest.sort_by_key(|a| std::cmp::Reverse(a.1));
    let mut out = vec![DEFAULT_PORT];
    for (p, _) in rest {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// `(port, modified)` of every `token-<port>.txt` in `dir`.
fn token_files(dir: &Path) -> Vec<(u16, SystemTime)> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    rd.flatten()
        .filter_map(|e| {
            let port = port_of_token_file(e.file_name().to_str()?)?;
            let modified = e.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
            Some((port, modified))
        })
        .collect()
}

/// Token for `port`: `--token`; `--token-file`; else that port's own file in the token folder
/// (none when it does not exist).
fn token_for(g: &Given, port: u16, dir: Option<&Path>) -> Result<Option<String>, String> {
    if let Some(t) = &g.token {
        return Ok(Some(t.clone()));
    }
    if let Some(f) = &g.token_file {
        return read_token_file(f).map_err(|e| format!("cannot read token file {}: {e}", f.display()));
    }
    Ok(dir.and_then(|d| read_token_file(&d.join(format!("token-{port}.txt"))).ok().flatten()))
}

/// Every daemon to try, in order, each with the token it may be sent.
pub fn candidates(g: &Given, dir: Option<&Path>) -> Result<Vec<Daemon>, String> {
    // A token the user typed goes to the port they named, never to ports found by scanning.
    if g.token.is_some() && g.port.is_none() {
        return Err("--token needs --port (without them each port gets only its own token file)".into());
    }
    let files = dir.map(token_files).unwrap_or_default();
    ports_to_try(g.port, g.token_file.as_deref(), &files)
        .into_iter()
        .map(|port| Ok(Daemon { port, token: token_for(g, port, dir)? }))
        .collect()
}

/// Every daemon for which `probe` (normally [`status`]) succeeds, with its reply, in candidate
/// order. All candidates are asked at once: a dead port can take the whole connect timeout.
/// None answers: [`NOT_RUNNING`], or [`rejected_token`] when one refused the token.
pub fn find_all(
    g: &Given,
    dir: Option<&Path>,
    probe: impl Fn(&Daemon) -> Result<Value, String> + Sync,
) -> Result<Vec<(Daemon, Value)>, String> {
    let explicit = g.port.is_some() || g.token_file.is_some();
    let cands = candidates(g, dir)?;
    let probe = &probe;
    let replies: Vec<Result<Value, String>> = std::thread::scope(|s| {
        let handles: Vec<_> = cands.iter().map(|d| s.spawn(move || probe(d))).collect();
        handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err("probe panicked".into()))).collect()
    });
    let mut found = Vec::new();
    let mut last_err = None;
    let mut rejected = None;
    for (d, r) in cands.into_iter().zip(replies) {
        match r {
            Ok(v) => found.push((d, v)),
            Err(e) => {
                if e.starts_with(UNAUTHORIZED) {
                    rejected = rejected.or(Some(d.port));
                }
                last_err = Some(format!("winseatd on 127.0.0.1:{}: {e}", d.port));
            }
        }
    }
    match (last_err, rejected) {
        _ if !found.is_empty() => Ok(found),
        // Asked for one port: say what went wrong there.
        (Some(e), _) if explicit => Err(e),
        // Something runs, but our token file is not its token.
        (_, Some(port)) => Err(rejected_token(port)),
        _ => Err(NOT_RUNNING.into()),
    }
}

/// The replies of one poll as one list.
#[derive(Debug, Clone, PartialEq)]
pub struct Merged {
    /// The first reply, with the `apps` of every reply.
    pub status: Value,
    /// Ports of the daemons that answered, once each.
    pub ports: Vec<u16>,
    /// `(app_id, daemon)` of every app row, in row order.
    pub owners: Vec<(String, Daemon)>,
}

/// Merge the replies; a port seen twice counts once (the first). `None` when there are none.
pub fn merge(replies: &[(Daemon, Value)]) -> Option<Merged> {
    let mut status = replies.first()?.1.clone();
    let (mut ports, mut apps, mut owners) = (Vec::new(), Vec::new(), Vec::new());
    for (d, v) in replies {
        if ports.contains(&d.port) {
            continue;
        }
        ports.push(d.port);
        for app in v["apps"].as_array().into_iter().flatten() {
            owners.push((crate::view::text(&app["app_id"]), d.clone()));
            apps.push(app.clone());
        }
    }
    if let Some(o) = status.as_object_mut() {
        o.insert("apps".into(), Value::Array(apps));
    }
    Some(Merged { status, ports, owners })
}

impl Merged {
    /// The daemon port of every app row, in row order.
    pub fn row_ports(&self) -> Vec<u16> {
        self.owners.iter().map(|(_, d)| d.port).collect()
    }
}

/// The daemon on `port` with a row for `app_id`. By port too: two daemons may both report the
/// same `app-<pid>` (each attached to the same app).
pub fn daemon_for(owners: &[(String, Daemon)], port: u16, app_id: &str) -> Option<Daemon> {
    owners.iter().find(|(id, d)| d.port == port && id == app_id).map(|(_, d)| d.clone())
}

// ---------------------------------------------------------------------------------------------
// panel.json

/// `panel.json` next to the token files.
pub fn panel_file() -> Option<PathBuf> {
    data_dir().map(|d| d.join("panel.json"))
}

/// Saved window position (physical pixels), if the file holds a valid one.
pub fn load_position(path: &Path) -> Option<(i32, i32)> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let x = i32::try_from(v["x"].as_i64()?).ok()?;
    let y = i32::try_from(v["y"].as_i64()?).ok()?;
    Some((x, y))
}

/// Only a convenience: errors are ignored, the panel works without it.
pub fn save_position(path: &Path, x: i32, y: i32) {
    let write = || -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json!({ "x": x, "y": y }).to_string())?;
        std::fs::rename(&tmp, path)
    };
    let _ = write();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::Mutex;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("winseat-panel-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn token(dir: &Path, port: u16, text: &str, secs: u64) {
        let p = dir.join(format!("token-{port}.txt"));
        std::fs::write(&p, format!("{text}\n")).unwrap();
        let f = std::fs::File::options().write(true).open(&p).unwrap();
        f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)).unwrap();
    }

    #[test]
    fn discovery_order() {
        let t = |s: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        let files = [(51000, t(10)), (47800, t(50)), (52000, t(30)), (53000, t(20))];
        assert_eq!(ports_to_try(None, None, &files), vec![47800, 52000, 53000, 51000]);
        assert_eq!(ports_to_try(None, None, &[]), vec![47800]);
        assert_eq!(ports_to_try(Some(9000), None, &files), vec![9000]);
        let f = PathBuf::from("dir").join("token-51000.txt");
        assert_eq!(ports_to_try(None, Some(f.as_path()), &files), vec![51000]);
        assert_eq!(ports_to_try(None, Some(Path::new("my-token.txt")), &files), vec![47800]);
        assert_eq!(ports_to_try(Some(1), Some(f.as_path()), &files), vec![1]);
        assert_eq!(port_of_token_file("token-47800.txt"), Some(47800));
        assert_eq!(port_of_token_file("token-0.txt"), None);
        assert_eq!(port_of_token_file("token-x.txt"), None);
        assert_eq!(port_of_token_file("token-70000.txt"), None);
        assert_eq!(port_of_token_file("token-47800.txt.tmp-12"), None);
    }

    #[test]
    fn each_scanned_port_gets_only_its_own_token() {
        let dir = temp_dir("tokens");
        token(&dir, 51000, "old", 1000);
        token(&dir, 52000, "new", 3000);
        token(&dir, 53000, "mid", 2000);
        let c = candidates(&Given::default(), Some(&dir)).unwrap();
        assert_eq!(
            c,
            vec![
                Daemon { port: 47800, token: None },
                Daemon { port: 52000, token: Some("new".into()) },
                Daemon { port: 53000, token: Some("mid".into()) },
                Daemon { port: 51000, token: Some("old".into()) },
            ]
        );
        // Every candidate is asked; all that answer are kept, in candidate order.
        let tried = Mutex::new(Vec::new());
        let found = find_all(&Given::default(), Some(&dir), |d| {
            tried.lock().unwrap().push(d.port);
            if d.port == 53000 || d.port == 51000 { Ok(json!({"ok": true})) } else { Err("nothing there".into()) }
        })
        .unwrap();
        let got: Vec<_> = found.iter().map(|(d, v)| (d.port, d.token.as_deref(), v["ok"].as_bool())).collect();
        assert_eq!(got, vec![(53000, Some("mid"), Some(true)), (51000, Some("old"), Some(true))]);
        let mut tried = tried.into_inner().unwrap();
        tried.sort();
        assert_eq!(tried, vec![47800, 51000, 52000, 53000]);
        // None answers: "not running"; an explicit port says what went wrong there.
        let none = find_all(&Given::default(), Some(&dir), |_| Err("refused".into())).unwrap_err();
        assert_eq!(none, NOT_RUNNING);
        let one = Given { port: Some(51000), ..Given::default() };
        let e = find_all(&one, Some(&dir), |_| Err("refused".into())).unwrap_err();
        assert!(e.contains("127.0.0.1:51000") && e.contains("refused"), "{e}");
        // Explicit port: that port's own token file.
        assert_eq!(candidates(&one, Some(&dir)).unwrap(), vec![Daemon { port: 51000, token: Some("old".into()) }]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_refused_token_is_not_reported_as_not_running() {
        let dir = temp_dir("stale");
        token(&dir, 51000, "stale", 1000);
        token(&dir, 52000, "other", 2000);
        let probe = |d: &Daemon| -> Result<Value, String> {
            match d.port {
                51000 => Err(format!("{UNAUTHORIZED}missing or wrong X-Winseat-Token header")),
                _ => Err("connection refused".to_string()),
            }
        };
        let e = find_all(&Given::default(), Some(&dir), probe).unwrap_err();
        assert_eq!(e, rejected_token(51000));
        assert!(e.contains("127.0.0.1:51000") && e.contains("rejected the token"), "{e}");
        // Another daemon answering still wins.
        let found = find_all(&Given::default(), Some(&dir), |d| match d.port {
            51000 => Err(format!("{UNAUTHORIZED}bad token")),
            52000 => Ok(json!({"ok": true})),
            _ => Err("connection refused".into()),
        })
        .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0.port, 52000);
        // An explicit port still says what went wrong there.
        let one = Given { port: Some(51000), ..Given::default() };
        let e = find_all(&one, Some(&dir), probe).unwrap_err();
        assert!(e.contains("127.0.0.1:51000") && e.contains(UNAUTHORIZED), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn typed_token_only_with_typed_port() {
        let dir = temp_dir("typed");
        token(&dir, 47800, "from-file", 1000);
        let typed = Given { token: Some("given".into()), ..Given::default() };
        assert!(candidates(&typed, Some(&dir)).unwrap_err().contains("--token needs --port"));
        let probed = std::sync::atomic::AtomicBool::new(false);
        let r = find_all(&typed, Some(&dir), |_| {
            probed.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(json!({}))
        });
        assert!(r.is_err());
        assert!(!probed.into_inner(), "nothing is sent when --token comes without --port");
        let both = Given { port: Some(47800), token: Some("given".into()), ..Given::default() };
        assert_eq!(candidates(&both, Some(&dir)).unwrap(), vec![Daemon { port: 47800, token: Some("given".into()) }]);
        // --token-file: one port (from its name, else 47800) with that file's token.
        let tf = dir.join("other.txt");
        std::fs::write(&tf, "\n  tf  \n").unwrap();
        let by_file = Given { token_file: Some(tf), ..Given::default() };
        assert_eq!(candidates(&by_file, Some(&dir)).unwrap(), vec![Daemon { port: 47800, token: Some("tf".into()) }]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn d(port: u16, token: &str) -> Daemon {
        Daemon { port, token: Some(token.into()) }
    }

    #[test]
    fn merge_replies() {
        let a = json!({"ok": true, "apps": [{"app_id": "app-1"}, {"app_id": "app-2"}], "devices": {"mice": 1}});
        let b = json!({"ok": true, "apps": [{"app_id": "app-7"}], "devices": {"mice": 9}});
        let m = merge(&[(d(47800, "a"), a.clone()), (d(62334, "b"), b.clone())]).unwrap();
        assert_eq!(m.ports, vec![47800, 62334]);
        let ids: Vec<_> = m.status["apps"].as_array().unwrap().iter().map(|x| x["app_id"].clone()).collect();
        assert_eq!(ids, vec![json!("app-1"), json!("app-2"), json!("app-7")]);
        assert_eq!(m.status["devices"]["mice"], 1, "devices of the first reply");
        let rows: Vec<_> = m.owners.iter().map(|(id, d)| (id.as_str(), d.port)).collect();
        assert_eq!(rows, vec![("app-1", 47800), ("app-2", 47800), ("app-7", 62334)]);
        // The same port twice: once.
        let dup = merge(&[(d(47800, "a"), a.clone()), (d(47800, "a"), a.clone())]).unwrap();
        assert_eq!((dup.ports.len(), dup.owners.len()), (1, 2));
        assert_eq!(dup.status["apps"].as_array().unwrap().len(), 2);
        // A reply without apps; no replies at all.
        let empty = merge(&[(d(1, "x"), json!({"ok": true}))]).unwrap();
        assert_eq!((empty.status["apps"].clone(), empty.ports), (json!([]), vec![1]));
        assert_eq!(merge(&[]), None);
    }

    #[test]
    fn one_candidate_failing() {
        let dir = temp_dir("merge");
        token(&dir, 62334, "b", 1000);
        token(&dir, 51000, "dead", 2000);
        let found = find_all(&Given::default(), Some(&dir), |d| match d.port {
            47800 => Ok(json!({"ok": true, "apps": [{"app_id": "app-1"}]})),
            62334 => Ok(json!({"ok": true, "apps": [{"app_id": "app-2"}]})),
            _ => Err("refused".into()),
        })
        .unwrap();
        let m = merge(&found).unwrap();
        assert_eq!(m.ports, vec![47800, 62334]);
        assert_eq!(m.owners.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn daemon_for_a_row() {
        let a = json!({"ok": true, "apps": [{"app_id": "app-1"}]});
        let b = json!({"ok": true, "apps": [{"app_id": "app-2"}, {"app_id": "app-1"}]});
        let m = merge(&[(d(47800, "a"), a), (d(62334, "b"), b)]).unwrap();
        assert_eq!(daemon_for(&m.owners, 62334, "app-2"), Some(d(62334, "b")));
        // The same app_id on two daemons: each row goes to its own daemon.
        let rows: Vec<_> = m.owners.iter().map(|(id, d)| (id.as_str(), d.port)).collect();
        assert_eq!(rows, vec![("app-1", 47800), ("app-2", 62334), ("app-1", 62334)]);
        assert_eq!(m.row_ports(), vec![47800, 62334, 62334]);
        assert_eq!(daemon_for(&m.owners, 47800, "app-1"), Some(d(47800, "a")));
        assert_eq!(daemon_for(&m.owners, 62334, "app-1"), Some(d(62334, "b")));
        // A port without that app, an unknown app.
        assert_eq!(daemon_for(&m.owners, 47800, "app-2"), None);
        assert_eq!(daemon_for(&m.owners, 47800, "app-9"), None);
        assert_eq!(daemon_for(&m.owners, 1, "app-1"), None);
    }

    #[test]
    fn clean_drops_control_characters() {
        assert_eq!(clean("a\x1b]0;pwned\x07b\u{9b}c\td\r\n"), "a]0;pwnedbcd");
        assert_eq!(clean("שלום abc 123"), "שלום abc 123");
        assert_eq!(clean("\u{7f}x"), "x");
    }

    #[test]
    fn http_messages() {
        let d = Daemon { port: 47811, token: Some("tok".into()) };
        let req = String::from_utf8(request(&d, "status", &json!({}))).unwrap();
        assert!(req.starts_with("POST /v1/status HTTP/1.1\r\n"), "{req}");
        assert!(req.contains("Host: 127.0.0.1:47811\r\n"));
        assert!(req.contains("Content-Type: application/json\r\n"));
        assert!(req.contains("X-Winseat-Token: tok\r\n"));
        assert!(req.ends_with("\r\n\r\n{}"), "{req}");
        let anon = String::from_utf8(request(&Daemon { port: 1, token: None }, "status", &json!({}))).unwrap();
        assert!(!anon.contains("X-Winseat-Token"));
        let (s, v) = parse_reply(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n{\"ok\":true}").unwrap();
        assert_eq!((s, v["ok"].as_bool()), (200, Some(true)));
        assert!(parse_reply(b"HTTP/1.1 200 OK\r\n").is_err());
        assert!(parse_reply(b"SSH-2.0\r\n\r\n{}").is_err());
        assert!(parse_reply(b"HTTP/1.1 200 OK\r\n\r\nnot json").is_err());
    }

    #[test]
    fn against_a_fake_daemon() {
        let l = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for (head, reply) in [
                ("200 OK", "{\"ok\":true,\"apps\":[]}"),
                ("200 OK", "{\"ok\":false,\"code\":\"unauthorized\",\"error\":\"bad\\u001b[31m token\"}"),
                // An older daemon: 401 without a code.
                ("401 Unauthorized", "{\"ok\":false,\"error\":\"wrong token\"}"),
            ] {
                let (mut s, _) = l.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                assert!(req.contains("X-Winseat-Token: tok\r\n"), "{req}");
                let out = format!("HTTP/1.1 {head}\r\nContent-Length: {}\r\n\r\n{reply}", reply.len());
                s.write_all(out.as_bytes()).unwrap();
            }
        });
        let d = Daemon { port, token: Some("tok".into()) };
        assert_eq!(status(&d).unwrap()["apps"], json!([]));
        assert_eq!(status(&d).unwrap_err(), "unauthorized: bad[31m token");
        let e = status(&d).unwrap_err();
        assert!(e.starts_with(UNAUTHORIZED), "{e}");
        server.join().unwrap();
    }

    #[test]
    fn position_file() {
        let dir = temp_dir("pos");
        let path = dir.join("sub").join("panel.json");
        assert_eq!(load_position(&path), None);
        save_position(&path, 120, -5);
        assert_eq!(load_position(&path), Some((120, -5)));
        std::fs::write(&path, "{\"x\": \"a\", \"y\": 1}").unwrap();
        assert_eq!(load_position(&path), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
