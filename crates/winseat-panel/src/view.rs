//! The `status` reply → what the panel shows, and the burn-in timing. Pure functions (unit tested,
//! no GUI); main.rs copies the result into the Slint models.

use std::time::Duration;

use serde_json::Value;

use crate::daemon::clean;

/// Between the counters (three monospace spaces).
pub const GAP: &str = "   ";
/// Monospace characters of the counters line that fit in a row (416 px at about 6 px each).
pub const COUNTER_CHARS: usize = 68;
pub const HINT: &str = "yours until you leave";
/// Burn-in care: the content moves to the next offset every 3 minutes...
pub const SHIFT_EVERY: Duration = Duration::from_secs(180);
pub const OFFSETS: [(i32, i32); 6] = [(0, 0), (1, 0), (1, 1), (0, 1), (2, 1), (1, 2)];
/// ...and dims to 70 % after a minute without a change and without the pointer over it.
pub const DIM_AFTER: Duration = Duration::from_secs(60);

/// One app row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowView {
    pub app_id: String,
    /// Port of the daemon that reported the row (0 when unknown): `set_owner` goes there.
    pub port: u16,
    pub name: String,
    /// The name starts right-to-left (Hebrew, Arabic, ...): aligned to the right.
    pub rtl: bool,
    /// `exe · 32-bit · hook`.
    pub file: String,
    /// `(label, value)` of the counters line.
    pub counters: Vec<(String, String)>,
    /// "yours until you leave" at the end of the counters line.
    pub hint: bool,
    /// The chosen switch label: `agent`, `auto`, `you`, or empty when unknown.
    pub owner: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelView {
    pub rows: Vec<RowView>,
    /// `N windows`.
    pub windows: String,
    /// `mice N   keyboards N`.
    pub devices: String,
    /// The compact view's footer: windows, mice, keyboards, `w 1  m 1  k 1`.
    pub devices_short: String,
    /// `127.0.0.1:PORT`, more daemons as `127.0.0.1:47800, :62334`.
    pub address: String,
}

/// `ports`: the daemons that answered; `row_ports`: the daemon of each app row, in row order.
pub fn panel_view(status: &Value, ports: &[u16], row_ports: &[u16]) -> PanelView {
    let rows: Vec<RowView> = status["apps"]
        .as_array()
        .map(|a| {
            a.iter()
                .enumerate()
                .map(|(i, app)| RowView { port: row_ports.get(i).copied().unwrap_or(0), ..row_view(app) })
                .collect()
        })
        .unwrap_or_default();
    let dev = &status["devices"];
    PanelView {
        windows: windows_label(rows.len()),
        devices: format!("mice {}{GAP}keyboards {}", count(&dev["mice"]), count(&dev["keyboards"])),
        devices_short: format!("w {}  m {}  k {}", rows.len(), count(&dev["mice"]), count(&dev["keyboards"])),
        address: address_text(ports),
        rows,
    }
}

/// `127.0.0.1:47800, :62334`.
pub fn address_text(ports: &[u16]) -> String {
    let parts: Vec<String> =
        ports.iter().enumerate().map(|(i, p)| if i == 0 { format!("127.0.0.1:{p}") } else { format!(":{p}") }).collect();
    parts.join(", ")
}

pub fn row_view(app: &Value) -> RowView {
    let name = app_name(app);
    let hint = yours_until_leave(app);
    RowView {
        app_id: text(&app["app_id"]),
        port: 0,
        rtl: is_rtl(&name),
        name,
        file: file_line(app),
        counters: fit_counters(counter_parts(app), hint),
        hint,
        owner: owner_label(app["owner"].as_str()),
    }
}

/// A string (control characters removed) or a number as text; anything else is empty.
pub fn text(v: &Value) -> String {
    match v {
        Value::String(s) => clean(s),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn count(v: &Value) -> String {
    v.as_u64().map(|n| n.to_string()).unwrap_or_else(|| "0".into())
}

/// Title, else the exe without `.exe`, else the app_id.
pub fn app_name(app: &Value) -> String {
    let title = text(&app["title"]);
    if !title.trim().is_empty() {
        return title.trim().to_string();
    }
    let exe = text(&app["exe"]);
    if !exe.is_empty() {
        let lower = exe.to_ascii_lowercase();
        return if lower.ends_with(".exe") { exe[..exe.len() - 4].to_string() } else { exe };
    }
    let id = text(&app["app_id"]);
    if id.is_empty() { "?".into() } else { id }
}

/// `exe · 32-bit · hook` from whatever is known.
pub fn file_line(app: &Value) -> String {
    let mut parts = Vec::new();
    let exe = text(&app["exe"]);
    if !exe.is_empty() {
        parts.push(exe);
    }
    if let Some(b) = app["bits"].as_u64() {
        parts.push(format!("{b}-bit"));
    }
    let backend = text(&app["backend"]);
    if !backend.is_empty() {
        parts.push(
            match backend.as_str() {
                "hook" => "hook",
                "seat" => "off-screen seat",
                "cgevent" => "CGEvent",
                other => other,
            }
            .to_string(),
        );
    }
    parts.join(" · ")
}

/// `[(label, value)]` of the counters line; the cursor only when the game reports it.
pub fn counter_parts(app: &Value) -> Vec<(String, String)> {
    let mut parts = vec![
        ("act/s".to_string(), format!("{:.1}", app["actions_per_s"].as_f64().unwrap_or(0.0))),
        ("queue".to_string(), count(&app["queue"])),
        ("clicks".to_string(), format!("{}/{}", count(&app["clicks_delivered"]), count(&app["clicks"]))),
    ];
    if let Some((x, y)) = cursor(&app["game_cursor"]) {
        parts.push(("cursor".to_string(), format!("{x} {y}")));
    }
    parts
}

fn cursor(v: &Value) -> Option<(i64, i64)> {
    let a = v.as_array()?;
    if a.len() != 2 {
        return None;
    }
    let n = |v: &Value| v.as_i64().or_else(|| v.as_f64().filter(|f| f.is_finite()).map(|f| f.round() as i64));
    Some((n(&a[0])?, n(&a[1])?))
}

/// The counters line as plain text (what the row shows, label and value colours aside).
pub fn counters_text(parts: &[(String, String)], hint: bool) -> String {
    let mut out = parts.iter().map(|(l, v)| format!("{l} {v}")).collect::<Vec<_>>().join(GAP);
    if hint {
        out.push_str(GAP);
        out.push_str(HINT);
    }
    out
}

/// Too wide for the row: the cursor goes first.
pub fn fit_counters(mut parts: Vec<(String, String)>, hint: bool) -> Vec<(String, String)> {
    if counters_text(&parts, hint).chars().count() > COUNTER_CHARS && parts.last().is_some_and(|p| p.0 == "cursor") {
        parts.pop();
    }
    parts
}

/// An auto window the person has right now (the agent gets it back when they leave).
pub fn yours_until_leave(app: &Value) -> bool {
    app["owner"] == "auto" && app["owner_now"] == "human"
}

/// The `owner` value → the switch label shown as chosen.
pub fn owner_label(owner: Option<&str>) -> &'static str {
    match owner {
        Some("agent") => "agent",
        Some("auto") => "auto",
        Some("human") => "you",
        _ => "",
    }
}

/// A switch label → the `set_owner` value.
pub fn owner_value(label: &str) -> Option<&'static str> {
    match label {
        "agent" => Some("agent"),
        "auto" => Some("auto"),
        "you" => Some("human"),
        _ => None,
    }
}

pub fn windows_label(n: usize) -> String {
    if n == 1 { "1 window".into() } else { format!("{n} windows") }
}

/// Does the text start (first strong character) right-to-left, as Hebrew or Arabic? Digits,
/// spaces and punctuation are neutral; any other letter counts as left-to-right.
pub fn is_rtl(s: &str) -> bool {
    for c in s.chars() {
        if is_rtl_char(c) {
            return true;
        }
        if c.is_alphabetic() {
            return false;
        }
    }
    false
}

fn is_rtl_char(c: char) -> bool {
    let u = c as u32;
    // Arabic-Indic digits are weak, like 0-9.
    if matches!(u, 0x0660..=0x0669 | 0x06F0..=0x06F9) {
        return false;
    }
    // Hebrew, Arabic, Syriac, Thaana, NKo, Samaritan, Mandaic, Arabic extensions and
    // presentation forms, and the RTL ranges of the supplementary planes.
    matches!(u, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF)
}

/// Content offset after `elapsed`: the next one every 3 minutes.
pub fn burn_offset(elapsed: Duration) -> (i32, i32) {
    OFFSETS[(elapsed.as_secs() / SHIFT_EVERY.as_secs()) as usize % OFFSETS.len()]
}

pub fn should_dim(since_change: Duration, pointer_over: bool) -> bool {
    !pointer_over && since_change >= DIM_AFTER
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn app() -> Value {
        json!({
            "app_id": "app-4321", "pid": 4321, "exe": "retro3.exe", "title": "Retro III", "bits": 32,
            "backend": "hook", "owner": "auto", "owner_now": "human", "actions_per_s": 4.2, "queue": 0,
            "clicks": 128, "clicks_delivered": 128, "game_cursor": [320, 240], "busy": false
        })
    }

    fn with(mut v: Value, k: &str, x: Value) -> Value {
        v[k] = x;
        v
    }

    #[test]
    fn row_lines() {
        let r = row_view(&with(app(), "owner_now", json!("agent")));
        assert_eq!(r.name, "Retro III");
        assert!(!r.rtl);
        assert_eq!(r.file, "retro3.exe · 32-bit · hook");
        assert_eq!(counters_text(&r.counters, r.hint), "act/s 4.2   queue 0   clicks 128/128   cursor 320 240");
        assert!(!r.hint);
        assert_eq!(r.owner, "auto");
        assert_eq!(r.app_id, "app-4321");

        assert_eq!(app_name(&json!({"exe": "Game.EXE", "title": " "})), "Game");
        assert_eq!(app_name(&json!({"app_id": "app-1"})), "app-1");
        assert_eq!(file_line(&json!({"backend": "seat"})), "off-screen seat");
        assert_eq!(file_line(&json!({"bits": null})), "");
    }

    #[test]
    fn counters_and_cursor() {
        let no_cursor = counter_parts(&with(app(), "game_cursor", Value::Null));
        assert_eq!(no_cursor.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(), ["act/s", "queue", "clicks"]);
        let odd = counter_parts(&with(app(), "game_cursor", json!([1])));
        assert_eq!(odd.len(), 3);
        let float = counter_parts(&with(app(), "game_cursor", json!([10.4, 20.6])));
        assert_eq!(float[3], ("cursor".to_string(), "10 21".to_string()));
        let empty = counter_parts(&json!({}));
        assert_eq!(counters_text(&empty, false), "act/s 0.0   queue 0   clicks 0/0");
        let partial = counter_parts(&json!({"clicks": 5, "clicks_delivered": 3, "actions_per_s": 0.3}));
        assert_eq!(counters_text(&partial, false), "act/s 0.3   queue 0   clicks 3/5");
    }

    #[test]
    fn yours_until_you_leave() {
        // auto + the person has it now: the hint, and the cursor makes room for it.
        let r = row_view(&app());
        assert!(r.hint);
        assert_eq!(counters_text(&r.counters, r.hint), "act/s 4.2   queue 0   clicks 128/128   yours until you leave");
        // Short enough: the cursor stays.
        let short = fit_counters(vec![("cursor".into(), "1 2".into())], true);
        assert_eq!(short.len(), 1);
        assert!(!yours_until_leave(&with(app(), "owner_now", json!("agent"))));
        assert!(!yours_until_leave(&with(app(), "owner", json!("human"))));
        assert!(!yours_until_leave(&with(app(), "owner", json!("agent"))));
    }

    #[test]
    fn owner_names() {
        assert_eq!(owner_label(Some("agent")), "agent");
        assert_eq!(owner_label(Some("auto")), "auto");
        assert_eq!(owner_label(Some("human")), "you");
        assert_eq!(owner_label(Some("robot")), "");
        assert_eq!(owner_label(None), "");
        assert_eq!(owner_value("you"), Some("human"));
        assert_eq!(owner_value("agent"), Some("agent"));
        assert_eq!(owner_value("auto"), Some("auto"));
        assert_eq!(owner_value("human"), None);
    }

    #[test]
    fn panel_lines() {
        let s = json!({
            "ok": true,
            "apps": [app(), {"app_id": "app-9", "owner": "agent", "title": "מחשבון — Calculator"}],
            "devices": {"mice": 1, "keyboards": 2},
            "daemon": {"port": 47800}
        });
        let v = panel_view(&s, &[47800], &[47800, 47800]);
        assert_eq!(v.windows, "2 windows");
        assert_eq!(v.devices, "mice 1   keyboards 2");
        assert_eq!(v.address, "127.0.0.1:47800");
        assert_eq!(address_text(&[47800, 62334, 51000]), "127.0.0.1:47800, :62334, :51000");
        assert_eq!(v.rows.len(), 2);
        assert!(v.rows[1].rtl);
        assert_eq!(v.rows[1].owner, "agent");
        assert_eq!(windows_label(1), "1 window");
        assert_eq!(windows_label(0), "0 windows");
        let none = panel_view(&json!({"ok": true}), &[1], &[]);
        assert_eq!((none.rows.len(), none.devices.as_str()), (0, "mice 0   keyboards 0"));
    }

    #[test]
    fn rows_carry_their_daemon_port() {
        // The same app_id from two daemons: told apart by port.
        let s = json!({"ok": true, "apps": [{"app_id": "app-5"}, {"app_id": "app-5"}, {"app_id": "app-6"}]});
        let v = panel_view(&s, &[47800, 62334], &[47800, 62334]);
        let rows: Vec<_> = v.rows.iter().map(|r| (r.app_id.as_str(), r.port)).collect();
        // A row without a known port gets 0 (set_owner finds no daemon for it).
        assert_eq!(rows, vec![("app-5", 47800), ("app-5", 62334), ("app-6", 0)]);
        assert_eq!(row_view(&json!({"app_id": "app-1"})).port, 0);
    }

    #[test]
    fn server_strings_are_cleaned() {
        let r = row_view(&json!({
            "app_id": "app-\u{1b}1", "title": "Evil\u{1b}]0;x\u{7}\r\nTitle", "exe": "a\u{9b}.exe", "backend": "x\ty"
        }));
        assert_eq!(r.app_id, "app-1");
        assert_eq!(r.name, "Evil]0;xTitle");
        assert_eq!(r.file, "a.exe · xy");
        assert!(r.name.chars().chain(r.file.chars()).all(|c| !c.is_control()));
    }

    #[test]
    fn direction() {
        assert!(is_rtl("מחשבון — Calculator"));
        assert!(is_rtl("123 שלום")); // digits are weak: the Hebrew decides
        assert!(is_rtl("«عربي» 42"));
        assert!(!is_rtl("Calculator — מחשבון"));
        assert!(!is_rtl("Привет שלום"));
        assert!(!is_rtl("123"));
        assert!(!is_rtl("٣ abc"));
    }

    #[test]
    fn burn_in() {
        let s = Duration::from_secs;
        assert_eq!(burn_offset(s(0)), (0, 0));
        assert_eq!(burn_offset(s(179)), (0, 0));
        assert_eq!(burn_offset(s(180)), OFFSETS[1]);
        assert_eq!(burn_offset(s(180 * OFFSETS.len() as u64)), (0, 0));
        assert!(OFFSETS.iter().all(|&(x, y)| (0..=2).contains(&x) && (0..=2).contains(&y)));
        assert!(!should_dim(s(59), false));
        assert!(should_dim(s(60), false));
        assert!(!should_dim(s(600), true));
    }
}
