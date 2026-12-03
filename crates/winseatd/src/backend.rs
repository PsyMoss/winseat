//! What one app must offer, whatever the OS; `registry` builds the tools on top of it.
//! Windows (`winos::App`): the hook DLL over its pipe. Linux: the app in its own headless sway.
//! macOS (`macos::App`): CGEvents posted to the process.

use std::time::Duration;

use anyhow::Result;
use serde_json::Value;
use winseat_proto::{Button, Key};

use crate::capture::RgbImage;

/// Who drives the app right now (input tools refuse while `human` is true).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ownership {
    /// `agent` or `human`, as reported by `state` / `wait_idle`.
    pub owner: &'static str,
    /// Backend mode (`bot`/`human`/`auto` for the hook, `seat` on Linux, `cgevent` on macOS).
    pub mode: &'static str,
    /// Input tools must refuse (unless `force: true`).
    pub human: bool,
}

/// What the `status` tool shows of one app besides winseatd's own counters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Live {
    /// The configured owner as the API names it: `agent`, `auto` or `human`.
    pub owner: &'static str,
    /// Who has the app right now: `agent` or `human`.
    pub owner_now: &'static str,
    /// The game's own cursor (hook `gcursor`), when the hook knows it.
    pub game_cursor: Option<(i32, i32)>,
    /// The app's connection was in use, so these are the last known values.
    pub busy: bool,
}

/// Facts about the process for `status` (all optional: whatever is known).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Info {
    /// File name of the executable.
    pub exe: Option<String>,
    pub title: Option<String>,
    pub bits: Option<u32>,
}

/// API owner name for a backend mode: hook `bot` is `agent`; `auto` and `human` keep their
/// names; anything else (Linux `seat`, macOS `cgevent`) is always the agent's.
pub fn owner_of_mode(mode: &str) -> &'static str {
    match mode {
        "auto" => "auto",
        "human" => "human",
        _ => "agent",
    }
}

/// Did a hook `click` reply (`ok delivered`) say the game read the click?
// Only the Windows hook backend answers `ok delivered` / `gcursor`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn says_delivered(data: Option<&str>) -> bool {
    data.is_some_and(|d| d.split_whitespace().any(|w| w == "delivered"))
}

/// `<x> <y>` (hook `gcursor` reply data) → the point; anything else → None.
// Only the Windows hook backend answers `ok delivered` / `gcursor`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn parse_xy(data: Option<&str>) -> Option<(i32, i32)> {
    let mut it = data?.split_whitespace();
    let (x, y) = (it.next()?.parse().ok()?, it.next()?.parse().ok()?);
    it.next().is_none().then_some((x, y))
}

pub trait AppOps: Send + Sync {
    fn id(&self) -> &str;
    fn pid(&self) -> u32;
    /// `hook`, `seat` or `cgevent`.
    fn backend(&self) -> &'static str;
    fn ownership(&self) -> Result<Ownership>;
    /// Client-area size in pixels.
    fn size(&self) -> Result<(i32, i32)>;
    /// Picture of the client area, without focusing anything.
    fn capture(&self) -> Result<RgbImage>;

    fn move_to(&self, x: i32, y: i32) -> Result<()>;
    fn button(&self, button: Button, down: bool) -> Result<()>;
    fn click(&self, button: Button, hold_ms: u32) -> Result<()>;
    /// Click and tell whether the app is known to have read it (the Windows hook waits for a
    /// DirectInput read and answers `ok delivered`). Elsewhere nothing is known: false.
    fn click_delivered(&self, button: Button, hold_ms: u32) -> Result<bool> {
        self.click(button, hold_ms).map(|()| false)
    }
    /// `amount` notches (validated, non-zero): positive = up/away, or right when horizontal.
    fn wheel(&self, amount: i64, horizontal: bool) -> Result<()>;

    fn key_down(&self, key: Key) -> Result<()>;
    fn key_up(&self, key: Key) -> Result<()>;
    fn tap(&self, key: Key, hold_ms: u32) -> Result<()>;
    /// Modifiers (all but the last key) down, last key tapped, modifiers up in reverse; the
    /// modifiers are released even when a step fails.
    fn combo(&self, keys: &[Key], hold_ms: u32) -> Result<()>;
    /// Type `text` (length already checked) in logical order. Returns `{typed, keys, chars}`.
    fn type_text(&self, text: &str, hold_ms: u32, delay: Duration) -> Result<Value>;

    /// `owner` = `agent` / `human` / `auto`. Returns the reply fields.
    fn set_owner(&self, owner: &str) -> Result<Value>;
    /// Reply of the `state` tool.
    fn state(&self) -> Result<Value>;
    /// Owner now and then for `status`. Must be cheap and must not wait behind a long input
    /// call. Default (Linux, macOS): the agent always owns the app; no game cursor.
    fn live(&self) -> Result<Live> {
        let own = self.ownership()?;
        Ok(Live { owner: owner_of_mode(own.mode), owner_now: own.owner, game_cursor: None, busy: false })
    }
    /// Executable, title and bitness for `status` (default: unknown).
    fn info(&self) -> Info {
        Info::default()
    }
    /// Called once when the app is detached (or winseatd exits). Returns extra reply fields.
    fn close(&self) -> Value;
    /// Did winseatd start this app with `launch`? Only then may `detach {close: true}` end it.
    fn launched(&self) -> bool;
    /// `detach {close: true}`, after [`AppOps::close`]: end the launched app (only processes
    /// winseatd started). Returns extra reply fields (`closed`, and `killed` where counted).
    fn terminate(&self) -> Value;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_names() {
        assert_eq!(owner_of_mode("bot"), "agent");
        assert_eq!(owner_of_mode("auto"), "auto");
        assert_eq!(owner_of_mode("human"), "human");
        assert_eq!(owner_of_mode("seat"), "agent");
        assert_eq!(owner_of_mode("cgevent"), "agent");
    }

    #[test]
    fn delivered_from_reply_text() {
        assert!(says_delivered(Some("delivered")));
        assert!(says_delivered(Some("x delivered y")));
        assert!(!says_delivered(Some("")));
        assert!(!says_delivered(Some("undelivered")));
        assert!(!says_delivered(None));
    }

    #[test]
    fn game_cursor_reply() {
        assert_eq!(parse_xy(Some("320 240")), Some((320, 240)));
        assert_eq!(parse_xy(Some(" -5  7 ")), Some((-5, 7)));
        assert_eq!(parse_xy(Some("320")), None);
        assert_eq!(parse_xy(Some("1 2 3")), None);
        assert_eq!(parse_xy(Some("a b")), None);
        assert_eq!(parse_xy(None), None);
    }
}
