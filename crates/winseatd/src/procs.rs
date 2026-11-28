//! Pure helpers for attach-by-identity and the Windows `launch`: picking one process among
//! windowed candidates, walking parent links, and checking `launch` arguments.

use std::collections::{BTreeSet, HashMap};

use anyhow::{Result, anyhow, bail};
use serde_json::Value;

pub const DEFAULT_FIND_TIMEOUT_MS: u64 = 15_000;
pub const MAX_FIND_TIMEOUT_MS: u64 = 60_000;
const MAX_ARGS: usize = 1024;
/// CreateProcessW limit, in UTF-16 units without the final NUL.
const MAX_CMDLINE: usize = 32_766;

/// A process owning at least one visible top-level window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub pid: u32,
    /// Empty when it cannot be read.
    pub cmdline: String,
    /// Client area of its largest window, in pixels.
    pub area: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    None,
    One(u32),
    /// Still ambiguous after the tie-break: the tied pids.
    Many(Vec<u32>),
}

/// Case-insensitive substring test on a command line.
pub fn cmdline_matches(cmdline: &str, needle: &str) -> bool {
    cmdline.to_lowercase().contains(&needle.to_lowercase())
}

/// Tie-break: prefer processes without " --type=" (a Chromium browser process, not a
/// renderer/GPU child), then the largest window.
pub fn pick(cands: &[Candidate]) -> Pick {
    let main: Vec<&Candidate> = cands.iter().filter(|c| !cmdline_matches(&c.cmdline, " --type=")).collect();
    let pool: Vec<&Candidate> = if main.is_empty() { cands.iter().collect() } else { main };
    let Some(max) = pool.iter().map(|c| c.area).max() else {
        return Pick::None;
    };
    let top: BTreeSet<u32> = pool.iter().filter(|c| c.area == max).map(|c| c.pid).collect();
    match top.len() {
        1 => Pick::One(*top.iter().next().expect("one pid")),
        _ => Pick::Many(top.into_iter().collect()),
    }
}

/// Every pid whose recorded parent chain leads to `root` (root itself excluded). `pairs` are
/// (pid, parent pid); a parent that already exited still links if the pair was recorded.
pub fn descendants(root: u32, pairs: &[(u32, u32)]) -> BTreeSet<u32> {
    let parent: HashMap<u32, u32> = pairs.iter().copied().collect();
    let mut out = BTreeSet::new();
    for &pid in parent.keys() {
        let mut cur = pid;
        // Bounded: pid reuse can make cycles.
        for _ in 0..parent.len() {
            let Some(&pp) = parent.get(&cur) else { break };
            if pp == root {
                out.insert(pid);
                break;
            }
            if pp == 0 || pp == cur {
                break;
            }
            cur = pp;
        }
    }
    out.remove(&root);
    out
}

/// Windows command line for `argv` (MSVC quoting rules; argv[0] is only wrapped in quotes).
pub fn command_line(argv: &[String]) -> String {
    let mut s = String::new();
    for (i, a) in argv.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        let plain = !a.is_empty() && !a.contains([' ', '\t', '\n', '\u{b}', '"']);
        if plain {
            s.push_str(a);
        } else if i == 0 {
            s.push('"');
            s.push_str(a);
            s.push('"');
        } else {
            s.push('"');
            let mut slashes = 0;
            for c in a.chars() {
                match c {
                    '\\' => slashes += 1,
                    '"' => {
                        s.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                        s.push('"');
                        slashes = 0;
                    }
                    _ => {
                        s.extend(std::iter::repeat_n('\\', slashes));
                        s.push(c);
                        slashes = 0;
                    }
                }
            }
            s.extend(std::iter::repeat_n('\\', slashes * 2));
            s.push('"');
        }
    }
    s
}

/// Validated Windows `launch` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<String>,
    /// `find.cmdline_contains`.
    pub find: Option<String>,
    pub timeout_ms: u64,
}

fn no_nul(s: &str, what: &str) -> Result<()> {
    if s.contains('\0') {
        bail!("{what} contains U+0000");
    }
    Ok(())
}

/// Check `launch {command, env?, cwd?, find?: {cmdline_contains?, timeout_ms?}}` (Windows).
pub fn parse_launch(command: Option<&Value>, env: Option<&Value>, cwd: Option<&Value>, find: Option<&Value>) -> Result<LaunchSpec> {
    let arr = match command {
        None => bail!("missing command (an argv array, e.g. [\"notepad.exe\"])"),
        Some(Value::Array(a)) => a,
        Some(_) => bail!("command must be an array of strings (argv, e.g. [\"notepad.exe\", \"a.txt\"]); no shell is used"),
    };
    if arr.is_empty() {
        bail!("command must not be empty");
    }
    if arr.len() > MAX_ARGS {
        bail!("command has {} arguments (max {MAX_ARGS})", arr.len());
    }
    let mut argv = Vec::with_capacity(arr.len());
    for (i, v) in arr.iter().enumerate() {
        let s = v.as_str().ok_or_else(|| anyhow!("command[{i}] must be a string"))?;
        no_nul(s, &format!("command[{i}]"))?;
        argv.push(s.to_string());
    }
    if argv[0].trim().is_empty() {
        bail!("command[0] (the program) must not be empty");
    }
    if argv[0].contains('"') {
        bail!("command[0] must not contain '\"'");
    }
    if command_line(&argv).encode_utf16().count() > MAX_CMDLINE {
        bail!("command line is longer than {MAX_CMDLINE} characters");
    }

    let mut vars = Vec::new();
    match env {
        None => {}
        Some(Value::Object(m)) => {
            for (k, v) in m {
                if k.is_empty() || k.contains('=') {
                    bail!("env: bad variable name {k:?}");
                }
                no_nul(k, "env name")?;
                let v = v.as_str().ok_or_else(|| anyhow!("env.{k} must be a string"))?;
                no_nul(v, &format!("env.{k}"))?;
                vars.push((k.clone(), v.to_string()));
            }
        }
        Some(_) => bail!("env must be an object of strings"),
    }

    let cwd = match cwd {
        None => None,
        Some(Value::String(s)) if !s.trim().is_empty() => {
            no_nul(s, "cwd")?;
            Some(s.clone())
        }
        Some(_) => bail!("cwd must be a non-empty string"),
    };

    let (mut find_text, mut timeout_ms) = (None, DEFAULT_FIND_TIMEOUT_MS);
    match find {
        None => {}
        Some(Value::Object(m)) => {
            for (k, v) in m {
                match k.as_str() {
                    "cmdline_contains" if v.is_null() => {}
                    "cmdline_contains" => match v.as_str() {
                        Some(s) if !s.trim().is_empty() => find_text = Some(s.to_string()),
                        _ => bail!("find.cmdline_contains must be a non-empty string"),
                    },
                    "timeout_ms" if v.is_null() => {}
                    "timeout_ms" => match v.as_u64() {
                        Some(t) if t <= MAX_FIND_TIMEOUT_MS => timeout_ms = t,
                        _ => bail!("find.timeout_ms must be an integer 0..{MAX_FIND_TIMEOUT_MS}"),
                    },
                    other => bail!("find: unknown key {other:?} (cmdline_contains, timeout_ms)"),
                }
            }
        }
        Some(_) => bail!("find must be an object {{cmdline_contains?, timeout_ms?}}"),
    }
    Ok(LaunchSpec { argv, env: vars, cwd, find: find_text, timeout_ms })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn c(pid: u32, cmdline: &str, area: i64) -> Candidate {
        Candidate { pid, cmdline: cmdline.to_string(), area }
    }

    #[test]
    fn tie_break() {
        assert_eq!(pick(&[]), Pick::None);
        assert_eq!(pick(&[c(7, "", 0)]), Pick::One(7));
        // Chromium: the browser process wins over a bigger child window.
        let edge = [
            c(10, r#""msedge.exe" --type=renderer --user-data-dir=C:\t\p"#, 900),
            c(11, r#""msedge.exe" --user-data-dir=C:\t\p"#, 100),
            c(12, r#""msedge.exe" --TYPE=gpu-process"#, 500),
        ];
        assert_eq!(pick(&edge), Pick::One(11));
        // All children: the largest window.
        assert_eq!(pick(&[c(1, "x --type=a", 5), c(2, "x --type=b", 9)]), Pick::One(2));
        // Several browser processes: the largest; a tie stays ambiguous.
        assert_eq!(pick(&[c(3, "a", 50), c(4, "b", 80), c(5, "c --type=r", 999)]), Pick::One(4));
        assert_eq!(pick(&[c(3, "a", 80), c(4, "b", 80)]), Pick::Many(vec![3, 4]));
        // The same pid twice is not a tie.
        assert_eq!(pick(&[c(6, "a", 80), c(6, "a", 80)]), Pick::One(6));
    }

    #[test]
    fn cmdline_match() {
        assert!(cmdline_matches(r"C:\X\MSEDGE.EXE --user-data-dir=C:\Temp\P1", r"c:\temp\p1"));
        assert!(cmdline_matches("app.exe --title שלום", "שלום"));
        assert!(!cmdline_matches("app.exe", "other"));
    }

    #[test]
    fn descendant_walk() {
        // 100 -> 200 -> 300 -> 400; 500 unrelated; 600 child of exited 250 (recorded under 100).
        let pairs = [(100, 4), (200, 100), (300, 200), (400, 300), (500, 4), (250, 100), (600, 250)];
        let d = descendants(100, &pairs);
        assert_eq!(d.into_iter().collect::<Vec<_>>(), vec![200, 250, 300, 400, 600]);
        // Root itself already exited: children still count.
        assert_eq!(descendants(42, &[(43, 42), (44, 43)]).len(), 2);
        // Exited intermediate not recorded: the chain breaks.
        assert!(descendants(1, &[(3, 2)]).is_empty());
        // Cycles from pid reuse terminate; root is never its own descendant.
        let cyc = descendants(1, &[(1, 2), (2, 1), (5, 6), (6, 5)]);
        assert_eq!(cyc.into_iter().collect::<Vec<_>>(), vec![2]);
        assert!(descendants(9, &[(9, 9), (0, 0)]).is_empty());
    }

    #[test]
    fn command_lines() {
        let a = |v: &[&str]| command_line(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(a(&["notepad.exe", "a.txt"]), "notepad.exe a.txt");
        assert_eq!(a(&[r"C:\Program Files\X\x.exe", "a b", ""]), r#""C:\Program Files\X\x.exe" "a b" """#);
        assert_eq!(a(&["x", r#"say "hi""#]), r#"x "say \"hi\"""#);
        assert_eq!(a(&["x", r"C:\dir with space\"]), r#"x "C:\dir with space\\""#);
        assert_eq!(a(&["x", r#"a\"b c"#]), r#"x "a\\\"b c""#);
        assert_eq!(a(&["x", r"C:\no\quotes"]), r"x C:\no\quotes");
        assert_eq!(a(&["x", "--user-data-dir=C:\\פרופיל"]), "x --user-data-dir=C:\\פרופיל");
    }

    #[test]
    fn launch_args() {
        let s = parse_launch(Some(&json!(["msedge.exe", "--no-first-run"])), None, None, None).unwrap();
        assert_eq!(s.argv, vec!["msedge.exe", "--no-first-run"]);
        assert!(s.env.is_empty() && s.cwd.is_none() && s.find.is_none());
        assert_eq!(s.timeout_ms, DEFAULT_FIND_TIMEOUT_MS);

        let s = parse_launch(
            Some(&json!(["app.exe"])),
            Some(&json!({"LANG": "he_IL", "Path_X": ""})),
            Some(&json!(r"C:\work")),
            Some(&json!({"cmdline_contains": r"C:\t\p1", "timeout_ms": 3000})),
        )
        .unwrap();
        assert_eq!(s.env, vec![("LANG".to_string(), "he_IL".to_string()), ("Path_X".to_string(), String::new())]);
        assert_eq!(s.cwd.as_deref(), Some(r"C:\work"));
        assert_eq!(s.find.as_deref(), Some(r"C:\t\p1"));
        assert_eq!(s.timeout_ms, 3000);
        let s = parse_launch(Some(&json!(["a"])), None, None, Some(&json!({"timeout_ms": 0}))).unwrap();
        assert_eq!((s.find, s.timeout_ms), (None, 0));

        let bad = |cmd: Value, env: Option<Value>, cwd: Option<Value>, find: Option<Value>| {
            parse_launch(Some(&cmd), env.as_ref(), cwd.as_ref(), find.as_ref()).is_err()
        };
        assert!(parse_launch(None, None, None, None).is_err());
        assert!(bad(json!("notepad.exe"), None, None, None));
        assert!(bad(json!([]), None, None, None));
        assert!(bad(json!([" "]), None, None, None));
        assert!(bad(json!(["a", 1]), None, None, None));
        assert!(bad(json!(["a\u{0}"]), None, None, None));
        assert!(bad(json!(["a\"b"]), None, None, None));
        assert!(bad(json!(["a", "x".repeat(MAX_CMDLINE)]), None, None, None));
        assert!(bad(json!(["a"]), Some(json!({"A=B": "1"})), None, None));
        assert!(bad(json!(["a"]), Some(json!({"": "1"})), None, None));
        assert!(bad(json!(["a"]), Some(json!({"A": 1})), None, None));
        assert!(bad(json!(["a"]), Some(json!(["A"])), None, None));
        assert!(bad(json!(["a"]), None, Some(json!("")), None));
        assert!(bad(json!(["a"]), None, Some(json!(5)), None));
        assert!(bad(json!(["a"]), None, None, Some(json!("p"))));
        assert!(bad(json!(["a"]), None, None, Some(json!({"cmdline_contains": " "}))));
        assert!(bad(json!(["a"]), None, None, Some(json!({"timeout_ms": MAX_FIND_TIMEOUT_MS + 1}))));
        assert!(bad(json!(["a"]), None, None, Some(json!({"timeout_ms": -1}))));
        assert!(bad(json!(["a"]), None, None, Some(json!({"pid": 1}))));
    }
}
