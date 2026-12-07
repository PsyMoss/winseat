//! Command-line client of a running winseatd: `winseatd status [--json]`, `winseatd watch`,
//! `winseatd owner <app> <agent|auto|you>`. Talks to the HTTP door with one minimal HTTP/1.1
//! POST per call (std only; the server is ours, local and simple).
//!
//! Finding the daemon: `--port` / `--token-file` when given; else port 47800 with its token
//! file; else the other `token-<port>.txt` files in the token folder, newest first. The first
//! port that answers `status` wins.

use std::io::{IsTerminal, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::http::TOKEN_HEADER;
use crate::{startup, winutil};

pub const DEFAULT_PORT: u16 = 47800;
/// A local port either answers at once or nothing listens there.
const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
/// Characters of the title shown in the table.
const TITLE_MAX: usize = 40;
const NOT_RUNNING: &str = "no running winseatd found; start it with `winseatd serve`";
/// Start of the error [`post`] returns when the daemon refuses the token (HTTP 401).
const UNAUTHORIZED: &str = "unauthorized: ";

/// A running winseatd.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Daemon {
    pub port: u16,
    pub token: Option<String>,
}

/// How to reach the daemon, from the command line.
pub struct Given<'a> {
    pub port: Option<u16>,
    pub token: Option<&'a str>,
    pub token_file: Option<&'a Path>,
    pub no_token: bool,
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
pub fn parse_reply(raw: &[u8]) -> Result<(u16, Value)> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(|| anyhow!("incomplete HTTP reply"))?;
    let head = String::from_utf8_lossy(&raw[..end]);
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|_| head.starts_with("HTTP/1."))
        .ok_or_else(|| anyhow!("bad HTTP status line"))?;
    let body = serde_json::from_slice(&raw[end + 4..]).map_err(|e| anyhow!("reply is not JSON: {e}"))?;
    Ok((status, body))
}

/// Call `tool` on the daemon; `{ok:false}` replies become errors `code: message` (HTTP 401
/// always as `unauthorized: ...`).
pub fn post(d: &Daemon, tool: &str, args: &Value) -> Result<Value> {
    let addr = SocketAddr::from(([127, 0, 0, 1], d.port));
    let mut s = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)?;
    s.set_read_timeout(Some(REPLY_TIMEOUT))?;
    s.set_write_timeout(Some(REPLY_TIMEOUT))?;
    s.write_all(&request(d, tool, args))?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw)?;
    let (status, body) = parse_reply(&raw)?;
    if body["ok"] == true {
        return Ok(body);
    }
    let code = match body["code"].as_str() {
        _ if status == 401 => "unauthorized".to_string(),
        Some(c) => c.to_string(),
        None => format!("HTTP {status}"),
    };
    bail!("{}: {}", clean(&code), clean(body["error"].as_str().unwrap_or("request failed")))
}

/// Server-supplied text for the terminal: control characters (C0, DEL, C1) removed, so a window
/// title or an error cannot carry escape sequences into the user's terminal.
pub fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect()
}

// ---------------------------------------------------------------------------------------------
// Finding the daemon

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
    rest.sort_by(|a, b| b.1.cmp(&a.1));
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

/// Token for `port`: `--no-token` → none; `--token`; `--token-file`; else that port's file in
/// the token folder (none when it does not exist).
fn token_for(g: &Given, port: u16, dir: Option<&Path>) -> Result<Option<String>> {
    if g.no_token {
        return Ok(None);
    }
    if let Some(t) = g.token {
        return Ok(Some(t.to_string()));
    }
    if let Some(f) = g.token_file {
        return startup::read_token_file(f);
    }
    Ok(dir.and_then(|d| startup::read_token_file(&d.join(format!("token-{port}.txt"))).ok().flatten()))
}

/// The first daemon that answers `status`, with that reply.
pub fn find(g: &Given) -> Result<(Daemon, Value)> {
    let dir = startup::data_dir();
    let files = dir.as_deref().map(token_files).unwrap_or_default();
    // A token the user typed goes to the port they named, never to ports found by scanning.
    if g.token.is_some() && g.port.is_none() {
        bail!("--token needs --port (without them each port gets only its own token file)");
    }
    let explicit = g.port.is_some() || g.token_file.is_some();
    let mut last_err = None;
    let mut rejected = None;
    for port in ports_to_try(g.port, g.token_file, &files) {
        let d = Daemon { port, token: token_for(g, port, dir.as_deref())? };
        match post(&d, "status", &json!({})) {
            Ok(v) => return Ok((d, v)),
            Err(e) => {
                if e.to_string().starts_with(UNAUTHORIZED) {
                    rejected = rejected.or(Some(port));
                }
                last_err = Some(e.context(format!("winseatd on 127.0.0.1:{port}")));
            }
        }
    }
    Err(none_answered(explicit, last_err, rejected))
}

/// The error when no candidate answered `status`: with an explicit port, what went wrong there;
/// else, when a daemon refused the token (`rejected` = its port), that; else "not running".
fn none_answered(explicit: bool, last_err: Option<anyhow::Error>, rejected: Option<u16>) -> anyhow::Error {
    match (last_err, rejected) {
        (Some(e), _) if explicit => e,
        (_, Some(port)) => anyhow!("winseatd on 127.0.0.1:{port} rejected the token (stale token file?)"),
        _ => anyhow!(NOT_RUNNING),
    }
}

// ---------------------------------------------------------------------------------------------
// Table

/// OWNER column: agent / auto / you, `*` when the person has the app right now.
pub fn owner_label(owner: Option<&str>, owner_now: Option<&str>) -> String {
    let name = match owner {
        Some("agent") => "agent",
        Some("auto") => "auto",
        Some("human") => "you",
        _ => "?",
    };
    if owner_now == Some("human") { format!("{name}*") } else { name.to_string() }
}

/// At most `max` characters; longer text ends in `...`.
pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

fn cell(v: &Value) -> String {
    match v {
        Value::Null => "-".into(),
        Value::String(s) => clean(s),
        other => other.to_string(),
    }
}

/// The `status` reply as a plain ASCII table (the title is the last column, so a right-to-left
/// title cannot push the other columns around; it is also wrapped in bidi isolates).
#[cfg(test)]
pub fn format_table(status: &Value) -> String {
    format_table_colored(status, false)
}

/// The panel's palette (dim blue-green on black; see crates/winseat-panel/ui/panel.slint).
const FAINT: (u8, u8, u8) = (0x61, 0x79, 0x7a);
const VALUE: (u8, u8, u8) = (0x7a, 0x91, 0x92);
const NAME: (u8, u8, u8) = (0x8e, 0xa6, 0xa5);
const ACCENT: (u8, u8, u8) = (0x55, 0x89, 0x7b);
const YOU: (u8, u8, u8) = (0x7f, 0xa8, 0x98);
/// Lost clicks: the one warm colour, so a problem stands out.
const LOST: (u8, u8, u8) = (0xb0, 0x7a, 0x6a);

/// `s` in a 24-bit terminal colour.
fn paint(s: &str, (r, g, b): (u8, u8, u8)) -> String {
    format!("\x1b[38;2;{r};{g};{b}m{s}\x1b[0m")
}

/// Colour of one table cell (already padded), by column and content.
fn cell_colour(col: usize, raw: &str) -> (u8, u8, u8) {
    match col {
        0 | 8 => NAME,
        3 if raw.starts_with("you") => YOU,
        3 if raw.starts_with("agent") => ACCENT,
        3 => NAME,
        6 => match raw.split_once('/') {
            Some((d, t)) if d.parse::<u64>().ok() < t.parse::<u64>().ok() => LOST,
            _ => VALUE,
        },
        _ => VALUE,
    }
}

/// [`format_table`], optionally in the panel's colours (codes added after padding, so the
/// columns line up the same).
pub fn format_table_colored(status: &Value, color: bool) -> String {
    const HEAD: [&str; 9] = ["APP", "PID", "BITS", "OWNER", "ACT/S", "QUEUE", "CLICKS", "CURSOR", "TITLE"];
    let empty = Vec::new();
    let apps = status["apps"].as_array().unwrap_or(&empty);
    let mut rows: Vec<Vec<String>> = vec![HEAD.iter().map(|h| h.to_string()).collect()];
    for a in apps {
        let xy = |c: &Vec<Value>| (c.first().and_then(Value::as_i64), c.get(1).and_then(Value::as_i64));
        let cursor = match a["game_cursor"].as_array().map(xy) {
            Some((Some(x), Some(y))) => format!("{x},{y}"),
            _ => "-".into(),
        };
        let title = a["title"].as_str().map(|t| winutil::isolate(&truncate(&clean(t), TITLE_MAX))).unwrap_or_default();
        rows.push(vec![
            cell(&a["app_id"]),
            cell(&a["pid"]),
            cell(&a["bits"]),
            owner_label(a["owner"].as_str(), a["owner_now"].as_str()),
            format!("{:.1}", a["actions_per_s"].as_f64().unwrap_or(0.0)),
            cell(&a["queue"]),
            format!("{}/{}", a["clicks_delivered"].as_u64().unwrap_or(0), a["clicks"].as_u64().unwrap_or(0)),
            cursor,
            title,
        ]);
    }
    let cols = HEAD.len();
    let widths: Vec<usize> = (0..cols).map(|c| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0)).collect();
    let mut out = String::new();
    for (i, r) in rows.iter().enumerate() {
        let mut line = String::new();
        for (c, text) in r.iter().enumerate() {
            let padded = if c + 1 == cols { text.clone() } else { format!("{text:<w$}", w = widths[c]) };
            let shown = match (color, i) {
                (false, _) => padded,
                (true, 0) => paint(&padded, FAINT),
                (true, _) => {
                    // Colour the text, not the padding after it, so trailing spaces stay plain.
                    let pad = padded.len() - padded.trim_end().len();
                    format!("{}{}", paint(padded.trim_end(), cell_colour(c, text)), " ".repeat(pad))
                }
            };
            line.push_str(&shown);
            if c + 1 != cols {
                line.push_str("  ");
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    let faint = |s: String| if color { format!("{}\n", paint(s.trim_end(), FAINT)) } else { s };
    if apps.is_empty() {
        out.push_str(&faint("(no apps attached)\n".into()));
    }
    let dev = &status["devices"];
    let daemon = &status["daemon"];
    out.push_str(&faint(format!(
        "mice {}  keyboards {}  winseatd {} on 127.0.0.1:{}  (* = you have it now)\n",
        cell(&dev["mice"]),
        cell(&dev["keyboards"]),
        cell(&daemon["version"]),
        cell(&daemon["port"]),
    )));
    out
}

/// `--color auto|always|never`: auto = only when stdout is a terminal and NO_COLOR is unset.
pub fn use_color(mode: &str) -> Result<bool> {
    let on = match mode {
        "always" => true,
        "never" => false,
        "auto" => std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty()),
        other => bail!("--color takes auto, always or never (got {other:?})"),
    };
    if on {
        enable_ansi();
    }
    Ok(on)
}

// ---------------------------------------------------------------------------------------------
// owner

/// `agent` / `auto` / `you` (or `human`) → the `set_owner` value.
pub fn owner_arg(s: &str) -> Result<&'static str> {
    match s.to_ascii_lowercase().as_str() {
        "agent" => Ok("agent"),
        "auto" => Ok("auto"),
        "you" | "human" => Ok("human"),
        _ => bail!("owner must be agent, auto or you (got {s:?})"),
    }
}

/// The app named by `q`: its app_id, its pid, or a case-insensitive part of its title (which
/// must match exactly one app; several → error listing them).
pub fn resolve_app(apps: &[Value], q: &str) -> Result<String> {
    let id = |a: &Value| a["app_id"].as_str().unwrap_or("").to_string();
    if q.trim().is_empty() {
        bail!("name the app by app_id, pid or part of its title");
    }
    if let Some(a) = apps.iter().find(|a| a["app_id"] == q) {
        return Ok(id(a));
    }
    if let Ok(pid) = q.parse::<u64>() {
        if let Some(a) = apps.iter().find(|a| a["pid"].as_u64() == Some(pid)) {
            return Ok(id(a));
        }
    }
    let ql = q.to_lowercase();
    let hits: Vec<&Value> =
        apps.iter().filter(|a| a["title"].as_str().is_some_and(|t| t.to_lowercase().contains(&ql))).collect();
    match hits.as_slice() {
        [one] => Ok(id(one)),
        [] => bail!("no attached app matches {q:?} (app_id, pid or part of the title)"),
        many => {
            let list: Vec<String> = many
                .iter()
                .map(|a| format!("  {}  {}", id(a), winutil::isolate(a["title"].as_str().unwrap_or(""))))
                .collect();
            bail!("{} apps match {q:?}; name one by app_id:\n{}", many.len(), list.join("\n"))
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Commands

pub fn status(g: &Given, as_json: bool, color: bool) -> Result<()> {
    let (_, v) = find(g)?;
    let mut out = std::io::stdout().lock();
    if as_json {
        let mut v = v;
        if let Some(m) = v.as_object_mut() {
            m.remove("ok");
        }
        writeln!(out, "{}", serde_json::to_string_pretty(&v)?)?;
    } else {
        write!(out, "{}", format_table_colored(&v, color))?;
    }
    out.flush()?;
    Ok(())
}

/// Same table every `interval`, redrawn in place on a terminal; runs until Ctrl+C. Finds the
/// daemon again whenever it stops answering.
pub fn watch(g: &Given, interval: Duration, color: bool) -> Result<()> {
    let tty = std::io::stdout().is_terminal();
    if tty {
        enable_ansi();
    }
    let interval = interval.max(Duration::from_millis(100));
    let mut daemon: Option<Daemon> = None;
    loop {
        let text = match fetch(g, &mut daemon) {
            Ok(v) => format_table_colored(&v, color),
            Err(e) => format!("{}\n", clean(&format!("{e:#}"))),
        };
        let mut out = std::io::stdout().lock();
        if tty {
            // Cursor home + clear screen.
            write!(out, "\x1b[H\x1b[2J")?;
        }
        write!(out, "{text}")?;
        if !tty {
            writeln!(out)?;
        }
        out.flush()?;
        drop(out);
        std::thread::sleep(interval);
    }
}

fn fetch(g: &Given, daemon: &mut Option<Daemon>) -> Result<Value> {
    if let Some(d) = daemon.as_ref() {
        if let Ok(v) = post(d, "status", &json!({})) {
            return Ok(v);
        }
        *daemon = None;
    }
    let (d, v) = find(g)?;
    *daemon = Some(d);
    Ok(v)
}

pub fn owner(g: &Given, app: &str, who: &str) -> Result<()> {
    let owner = owner_arg(who)?;
    let (d, v) = find(g)?;
    let apps = v["apps"].as_array().cloned().unwrap_or_default();
    let id = resolve_app(&apps, app)?;
    post(&d, "set_owner", &json!({ "app_id": id, "owner": owner })).with_context(|| format!("set_owner {id}"))?;
    let shown = if owner == "human" { "you" } else { owner };
    println!("{id}: owner {shown}");
    Ok(())
}

/// Old Windows consoles show escape codes as text unless asked to interpret them.
#[cfg(windows)]
fn enable_ansi() {
    use windows_sys::Win32::System::Console::{
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_OUTPUT_HANDLE, SetConsoleMode,
    };
    // SAFETY: plain console calls on our own stdout handle; `mode` is a live local.
    unsafe {
        let h = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut mode = 0;
        if GetConsoleMode(h, &mut mode) != 0 {
            SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
        }
    }
}

#[cfg(not(windows))]
fn enable_ansi() {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn sample() -> Value {
        json!({
            "ok": true,
            "apps": [
                { "app_id": "app-4321", "pid": 4321, "bits": 32, "owner": "agent", "owner_now": "agent",
                  "actions_per_s": 4.2, "queue": 0, "clicks": 128, "clicks_delivered": 120,
                  "game_cursor": [320, 240], "title": "Retro" },
                { "app_id": "app-77", "pid": 77, "bits": null, "owner": "auto", "owner_now": "human",
                  "actions_per_s": 0.0, "queue": 2, "clicks": 0, "clicks_delivered": 0,
                  "game_cursor": null, "title": "A very long window title that goes on and on and on" },
                { "app_id": "app-9", "pid": 9, "bits": 64, "owner": "human", "owner_now": "human",
                  "actions_per_s": 0.0, "queue": 0, "clicks": 1, "clicks_delivered": 0,
                  "game_cursor": null, "title": "מחשבון — Calculator" }
            ],
            "devices": { "mice": 1, "keyboards": 2 },
            "daemon": { "port": 47800, "pid": 1, "version": "0.2.0" }
        })
    }

    #[test]
    fn table() {
        let t = format_table(&sample());
        let lines: Vec<&str> = t.lines().collect();
        assert!(lines[0].starts_with("APP"), "{t}");
        for h in ["PID", "BITS", "OWNER", "ACT/S", "QUEUE", "CLICKS", "CURSOR", "TITLE"] {
            assert!(lines[0].contains(h), "{h}: {t}");
        }
        // Columns line up: every value starts where its header does.
        let col = lines[0].find("OWNER").unwrap();
        assert_eq!(&lines[1][col..col + 5], "agent");
        assert_eq!(&lines[2][col..col + 5], "auto*");
        assert_eq!(&lines[3][col..col + 4], "you*");
        let col = lines[0].find("CLICKS").unwrap();
        assert!(lines[1][col..].starts_with("120/128"), "{t}");
        let col = lines[0].find("CURSOR").unwrap();
        assert!(lines[1][col..].starts_with("320,240"), "{t}");
        assert!(lines[2][col..].starts_with("- "), "{t}");
        assert!(lines[1].contains("4.2") && lines[2].contains("0.0"));
        assert!(lines[2].contains("..."), "long title cut: {t}");
        assert!(lines[3].contains("\u{2068}מחשבון — Calculator\u{2069}"), "{t}");
        assert!(t.contains("mice 1  keyboards 2"), "{t}");
        // Plain ASCII apart from the titles; no colours.
        assert!(lines[..3].iter().all(|l| !l.contains('\x1b')));
        let none = format_table(&json!({ "apps": [], "devices": {"mice": 1, "keyboards": 1}, "daemon": {} }));
        assert!(none.contains("(no apps attached)"), "{none}");
    }

    #[test]
    fn owner_names() {
        assert_eq!(owner_label(Some("agent"), Some("agent")), "agent");
        assert_eq!(owner_label(Some("auto"), Some("agent")), "auto");
        assert_eq!(owner_label(Some("auto"), Some("human")), "auto*");
        assert_eq!(owner_label(Some("human"), Some("human")), "you*");
        assert_eq!(owner_label(None, None), "?");
        assert_eq!(owner_arg("you").unwrap(), "human");
        assert_eq!(owner_arg("HUMAN").unwrap(), "human");
        assert_eq!(owner_arg("agent").unwrap(), "agent");
        assert_eq!(owner_arg("auto").unwrap(), "auto");
        assert!(owner_arg("bot").is_err());
        assert_eq!(truncate("abc", 3), "abc");
        assert_eq!(truncate("abcdef", 5), "ab...");
        assert_eq!(truncate("שלום עולם", 6), "שלו...");
    }

    #[test]
    fn app_by_id_pid_or_title() {
        let mut apps = sample()["apps"].as_array().unwrap().clone();
        assert_eq!(resolve_app(&apps, "app-77").unwrap(), "app-77");
        assert_eq!(resolve_app(&apps, "4321").unwrap(), "app-4321");
        assert_eq!(resolve_app(&apps, "retro").unwrap(), "app-4321");
        assert_eq!(resolve_app(&apps, "מחשבון").unwrap(), "app-9");
        assert!(resolve_app(&apps, "nothing like it").is_err());
        assert!(resolve_app(&apps, " ").is_err());
        apps.push(json!({ "app_id": "app-5", "pid": 5, "title": "Retro II" }));
        let e = resolve_app(&apps, "retro").unwrap_err().to_string();
        assert!(e.contains("2 apps match") && e.contains("app-4321") && e.contains("app-5"), "{e}");
    }

    #[test]
    fn colours_keep_the_columns() {
        let plain = format_table(&sample());
        let coloured = format_table_colored(&sample(), true);
        let strip = |s: &str| {
            let mut out = String::new();
            let mut it = s.chars();
            while let Some(c) = it.next() {
                if c == '\x1b' {
                    for d in it.by_ref() {
                        if d == 'm' {
                            break;
                        }
                    }
                } else {
                    out.push(c);
                }
            }
            out
        };
        assert_eq!(strip(&coloured), plain);
        assert!(coloured.contains("\x1b[38;2;"));
        assert_eq!(cell_colour(6, "3/5"), LOST);
        assert_eq!(cell_colour(6, "5/5"), VALUE);
        assert_eq!(cell_colour(3, "you*"), YOU);
    }

    #[test]
    fn clean_drops_control_characters() {
        assert_eq!(clean("a\x1b]0;pwned\x07b\u{9b}c\td"), "a]0;pwnedbcd");
        assert_eq!(clean("שלום abc"), "שלום abc");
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
        assert_eq!(port_of_token_file("token-47800.txt.tmp-12"), None);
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
        let (s, v) = parse_reply(b"HTTP/1.1 401 Unauthorized\r\n\r\n{\"ok\":false,\"code\":\"unauthorized\"}").unwrap();
        assert_eq!((s, v["code"].as_str()), (401, Some("unauthorized")));
        assert!(parse_reply(b"HTTP/1.1 200 OK\r\n").is_err());
        assert!(parse_reply(b"SSH-2.0\r\n\r\n{}").is_err());
        assert!(parse_reply(b"HTTP/1.1 200 OK\r\n\r\nnot json").is_err());
    }

    #[test]
    fn against_the_real_door() {
        // A real HTTP door on a free port: the client's request passes its checks (Host,
        // Content-Type, token) and the status reply comes back.
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let core = std::sync::Arc::new(crate::registry::Core::new(None));
            core.set_port(port);
            let (s, _) = l.accept().unwrap();
            crate::http::handle(&core, Some("tok"), port, s);
        });
        let v = post(&Daemon { port, token: Some("tok".into()) }, "status", &json!({})).unwrap();
        assert_eq!(v["daemon"]["port"], port);
        assert!(format_table(&v).contains("(no apps attached)"));
        server.join().unwrap();
    }

    #[test]
    fn a_refused_token_is_not_reported_as_not_running() {
        // The real door refuses a wrong token with 401; the error starts with UNAUTHORIZED.
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let core = std::sync::Arc::new(crate::registry::Core::new(None));
            core.set_port(port);
            let (s, _) = l.accept().unwrap();
            crate::http::handle(&core, Some("tok"), port, s);
        });
        let e = post(&Daemon { port, token: Some("stale".into()) }, "status", &json!({})).unwrap_err();
        assert!(e.to_string().starts_with(UNAUTHORIZED), "{e}");
        server.join().unwrap();
        // No candidate answered.
        let e = none_answered(false, Some(anyhow!("x")), Some(51000)).to_string();
        assert_eq!(e, "winseatd on 127.0.0.1:51000 rejected the token (stale token file?)");
        assert_eq!(none_answered(false, Some(anyhow!("refused")), None).to_string(), NOT_RUNNING);
        assert_eq!(none_answered(false, None, None).to_string(), NOT_RUNNING);
        // An explicit port: what went wrong there.
        assert_eq!(none_answered(true, Some(anyhow!("unauthorized: bad")), Some(1)).to_string(), "unauthorized: bad");
    }
}
