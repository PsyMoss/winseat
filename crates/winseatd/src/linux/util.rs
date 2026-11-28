//! Small helpers for the Linux seat backend: shell quoting, PATH lookup, and views from
//! `swaymsg -t get_tree`.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// Quote one word for a POSIX shell: safe words stay as they are, everything else goes in
/// single quotes (`'` itself becomes `'\''`). The empty string is `''`.
pub fn shell_quote(s: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
    if !s.is_empty() && s.chars().all(safe) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// `argv` as one shell command line (for logs).
pub fn shell_join(argv: &[String]) -> String {
    argv.iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" ")
}

/// Look `prog` up in PATH (an executable regular file).
pub fn which(prog: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(prog)).find(|p| {
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

/// One application window in a sway tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub pid: Option<u32>,
    /// Window title (`name`), as the app set it; never reordered.
    pub title: String,
    /// Wayland `app_id`, or the X11 class for Xwayland windows.
    pub app_id: Option<String>,
    /// `xdg_shell` or `xwayland`.
    pub shell: String,
    pub focused: bool,
    pub width: i64,
    pub height: i64,
}

/// Every view (window) in a `get_tree` reply, depth first (tiling, then floating nodes).
pub fn views(tree: &Value) -> Vec<View> {
    fn walk(n: &Value, out: &mut Vec<View>) {
        let is_view = n.get("shell").is_some_and(Value::is_string) || n.get("pid").is_some_and(Value::is_u64);
        if is_view {
            let s = |k: &str| n.get(k).and_then(Value::as_str).map(str::to_string);
            let class = n.get("window_properties").and_then(|w| w.get("class")).and_then(Value::as_str).map(str::to_string);
            let rect = n.get("rect");
            let dim = |k: &str| rect.and_then(|r| r.get(k)).and_then(Value::as_i64).unwrap_or(0);
            out.push(View {
                pid: n.get("pid").and_then(Value::as_u64).and_then(|p| u32::try_from(p).ok()),
                title: s("name").unwrap_or_default(),
                app_id: s("app_id").or(class),
                shell: s("shell").unwrap_or_default(),
                focused: n.get("focused").and_then(Value::as_bool).unwrap_or(false),
                width: dim("width"),
                height: dim("height"),
            });
        }
        for key in ["nodes", "floating_nodes"] {
            if let Some(kids) = n.get(key).and_then(Value::as_array) {
                for k in kids {
                    walk(k, out);
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(tree, &mut out);
    out
}

/// Last `max` bytes of a log file, as text (for error messages).
pub fn log_tail(path: &Path, max: usize) -> String {
    let data = std::fs::read(path).unwrap_or_default();
    let start = data.len().saturating_sub(max);
    String::from_utf8_lossy(&data[start..]).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn quoting() {
        assert_eq!(shell_quote("foot"), "foot");
        assert_eq!(shell_quote("/usr/bin/foot"), "/usr/bin/foot");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote("$HOME;rm -rf /"), "'$HOME;rm -rf /'");
        assert_eq!(shell_quote("שלום"), "'שלום'");
        let argv: Vec<String> = ["foot", "-e", "echo 'hi' שלום"].iter().map(|s| s.to_string()).collect();
        assert_eq!(shell_join(&argv), "foot -e 'echo '\\''hi'\\'' שלום'");
    }

    #[test]
    fn tree_views() {
        let tree = json!({
            "type": "root", "nodes": [
                { "type": "output", "name": "__i3", "nodes": [] },
                { "type": "output", "name": "HEADLESS-1", "nodes": [
                    { "type": "workspace", "name": "1", "nodes": [
                        { "type": "con", "name": "foot שלום", "pid": 4242, "app_id": "foot", "shell": "xdg_shell",
                          "focused": true, "rect": { "x": 0, "y": 0, "width": 1024, "height": 700 }, "nodes": [] }
                    ], "floating_nodes": [
                        { "type": "floating_con", "name": "X app", "pid": 77, "app_id": null, "shell": "xwayland",
                          "window_properties": { "class": "XTerm" }, "rect": { "width": 10, "height": 20 }, "nodes": [] }
                    ] }
                ] }
            ]
        });
        let v = views(&tree);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].pid, Some(4242));
        assert_eq!(v[0].title, "foot שלום");
        assert_eq!(v[0].app_id.as_deref(), Some("foot"));
        assert!(v[0].focused);
        assert_eq!((v[0].width, v[0].height), (1024, 700));
        assert_eq!(v[1].app_id.as_deref(), Some("XTerm"));
        assert_eq!(v[1].shell, "xwayland");
        assert!(views(&json!({ "type": "root", "nodes": [] })).is_empty());
    }
}
