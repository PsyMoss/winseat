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
    /// Called once when the app is detached (or winseatd exits). Returns extra reply fields.
    fn close(&self) -> Value;
    /// Did winseatd start this app with `launch`? Only then may `detach {close: true}` end it.
    fn launched(&self) -> bool;
    /// `detach {close: true}`, after [`AppOps::close`]: end the launched app (only processes
    /// winseatd started). Returns extra reply fields (`closed`, and `killed` where counted).
    fn terminate(&self) -> Value;
}
