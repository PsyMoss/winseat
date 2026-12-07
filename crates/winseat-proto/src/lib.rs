//! Winseat pipe protocol, shared by the hook DLL, the injector and tests.
//!
//! Text protocol, one command per line (UTF-8, `\n`). Every command gets exactly one reply
//! line: `ok`, `ok <data>` or `err <reason>`. See SPEC.md.

use std::fmt;

/// Default hold time for `click` and `tap`.
pub const DEFAULT_HOLD_MS: u32 = 120;
/// Upper bound for a hold time; longer holds would block the pipe for too long.
pub const MAX_HOLD_MS: u32 = 60_000;

/// Pipe name created by the hook inside process `pid`.
pub fn pipe_name(pid: u32) -> String {
    format!(r"\\.\pipe\winseat-{pid}")
}

/// Pipe name used before the project was renamed from VInput to Winseat (27.11.2026). The hook
/// serves it too and clients fall back to it, so old clients and old hooks still loaded in
/// running apps keep working.
pub fn legacy_pipe_name(pid: u32) -> String {
    format!(r"\\.\pipe\vinput-{pid}")
}

// ---------------------------------------------------------------------------------------------
// Errors

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError(pub String);

impl ParseError {
    fn new(msg: impl Into<String>) -> Self {
        ParseError(msg.into())
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ParseError {}

// ---------------------------------------------------------------------------------------------
// Mode / Button

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The game sees only virtual input; focus is faked.
    Bot,
    /// Everything passes through untouched.
    Human,
    /// Bot, but a real click into the foreground game window hands it to the human until the
    /// window stops being foreground.
    Auto,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Bot => "bot",
            Mode::Human => "human",
            Mode::Auto => "auto",
        }
    }

    pub fn parse(s: &str) -> Option<Mode> {
        match s.to_ascii_lowercase().as_str() {
            "bot" => Some(Mode::Bot),
            "human" => Some(Mode::Human),
            "auto" => Some(Mode::Auto),
            _ => None,
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
}

impl Button {
    pub fn as_str(self) -> &'static str {
        match self {
            Button::Left => "left",
            Button::Right => "right",
            Button::Middle => "middle",
        }
    }

    pub fn parse(s: &str) -> Option<Button> {
        match s.to_ascii_lowercase().as_str() {
            "left" | "l" => Some(Button::Left),
            "right" | "r" => Some(Button::Right),
            "middle" | "m" => Some(Button::Middle),
            _ => None,
        }
    }

    /// Bit in the `buttons=` field of `state`: left=1, right=2, middle=4.
    pub fn bit(self) -> u8 {
        match self {
            Button::Left => 1,
            Button::Right => 2,
            Button::Middle => 4,
        }
    }

    /// Index 0..2 (DirectInput button number: DIMOFS_BUTTON0 + index).
    pub fn index(self) -> u8 {
        match self {
            Button::Left => 0,
            Button::Right => 1,
            Button::Middle => 2,
        }
    }

    /// Windows virtual-key code of the button (VK_LBUTTON / VK_RBUTTON / VK_MBUTTON).
    pub fn vk(self) -> u8 {
        match self {
            Button::Left => 0x01,
            Button::Right => 0x02,
            Button::Middle => 0x04,
        }
    }
}

impl fmt::Display for Button {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// ---------------------------------------------------------------------------------------------
// Keys

/// A key with both its Windows virtual-key code and its DirectInput (DIK) code.
/// Either code may be 0 when unknown (e.g. `vk:<n>` with no table entry).
/// DIK code = PC set-1 scan code, with 0x80 set for E0-extended keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    pub vk: u8,
    pub dik: u8,
}

/// (name, VK, DIK). The first entry for a given (vk, dik) pair is the canonical name.
pub const KEY_TABLE: &[(&str, u8, u8)] = &[
    // letters
    ("a", 0x41, 0x1E),
    ("b", 0x42, 0x30),
    ("c", 0x43, 0x2E),
    ("d", 0x44, 0x20),
    ("e", 0x45, 0x12),
    ("f", 0x46, 0x21),
    ("g", 0x47, 0x22),
    ("h", 0x48, 0x23),
    ("i", 0x49, 0x17),
    ("j", 0x4A, 0x24),
    ("k", 0x4B, 0x25),
    ("l", 0x4C, 0x26),
    ("m", 0x4D, 0x32),
    ("n", 0x4E, 0x31),
    ("o", 0x4F, 0x18),
    ("p", 0x50, 0x19),
    ("q", 0x51, 0x10),
    ("r", 0x52, 0x13),
    ("s", 0x53, 0x1F),
    ("t", 0x54, 0x14),
    ("u", 0x55, 0x16),
    ("v", 0x56, 0x2F),
    ("w", 0x57, 0x11),
    ("x", 0x58, 0x2D),
    ("y", 0x59, 0x15),
    ("z", 0x5A, 0x2C),
    // digits (top row)
    ("1", 0x31, 0x02),
    ("2", 0x32, 0x03),
    ("3", 0x33, 0x04),
    ("4", 0x34, 0x05),
    ("5", 0x35, 0x06),
    ("6", 0x36, 0x07),
    ("7", 0x37, 0x08),
    ("8", 0x38, 0x09),
    ("9", 0x39, 0x0A),
    ("0", 0x30, 0x0B),
    // function keys
    ("f1", 0x70, 0x3B),
    ("f2", 0x71, 0x3C),
    ("f3", 0x72, 0x3D),
    ("f4", 0x73, 0x3E),
    ("f5", 0x74, 0x3F),
    ("f6", 0x75, 0x40),
    ("f7", 0x76, 0x41),
    ("f8", 0x77, 0x42),
    ("f9", 0x78, 0x43),
    ("f10", 0x79, 0x44),
    ("f11", 0x7A, 0x57),
    ("f12", 0x7B, 0x58),
    // control
    ("esc", 0x1B, 0x01),
    ("escape", 0x1B, 0x01),
    ("enter", 0x0D, 0x1C),
    ("return", 0x0D, 0x1C),
    ("space", 0x20, 0x39),
    ("tab", 0x09, 0x0F),
    ("backspace", 0x08, 0x0E),
    ("bksp", 0x08, 0x0E),
    // punctuation (US layout positions)
    ("minus", 0xBD, 0x0C),
    ("-", 0xBD, 0x0C),
    ("equals", 0xBB, 0x0D),
    ("=", 0xBB, 0x0D),
    ("lbracket", 0xDB, 0x1A),
    ("[", 0xDB, 0x1A),
    ("rbracket", 0xDD, 0x1B),
    ("]", 0xDD, 0x1B),
    ("semicolon", 0xBA, 0x27),
    (";", 0xBA, 0x27),
    ("apostrophe", 0xDE, 0x28),
    ("quote", 0xDE, 0x28),
    ("'", 0xDE, 0x28),
    ("grave", 0xC0, 0x29),
    ("backquote", 0xC0, 0x29),
    ("`", 0xC0, 0x29),
    ("backslash", 0xDC, 0x2B),
    ("\\", 0xDC, 0x2B),
    ("comma", 0xBC, 0x33),
    (",", 0xBC, 0x33),
    ("period", 0xBE, 0x34),
    (".", 0xBE, 0x34),
    ("slash", 0xBF, 0x35),
    ("/", 0xBF, 0x35),
    // modifiers
    ("shift", 0x10, 0x2A),
    ("lshift", 0xA0, 0x2A),
    ("rshift", 0xA1, 0x36),
    ("ctrl", 0x11, 0x1D),
    ("control", 0x11, 0x1D),
    ("lctrl", 0xA2, 0x1D),
    ("rctrl", 0xA3, 0x9D),
    ("alt", 0x12, 0x38),
    ("lalt", 0xA4, 0x38),
    ("ralt", 0xA5, 0xB8),
    ("option", 0x12, 0x38),
    ("lwin", 0x5B, 0xDB),
    ("rwin", 0x5C, 0xDC),
    // macOS names for the Windows key (Command on a Mac keyboard)
    ("cmd", 0x5B, 0xDB),
    ("command", 0x5B, 0xDB),
    ("apps", 0x5D, 0xDD),
    ("capslock", 0x14, 0x3A),
    ("numlock", 0x90, 0x45),
    ("scrolllock", 0x91, 0x46),
    // navigation
    ("up", 0x26, 0xC8),
    ("down", 0x28, 0xD0),
    ("left", 0x25, 0xCB),
    ("right", 0x27, 0xCD),
    ("home", 0x24, 0xC7),
    ("end", 0x23, 0xCF),
    ("pageup", 0x21, 0xC9),
    ("pgup", 0x21, 0xC9),
    ("pagedown", 0x22, 0xD1),
    ("pgdn", 0x22, 0xD1),
    ("insert", 0x2D, 0xD2),
    ("ins", 0x2D, 0xD2),
    ("delete", 0x2E, 0xD3),
    ("del", 0x2E, 0xD3),
    ("pause", 0x13, 0xC5),
    ("printscreen", 0x2C, 0xB7),
    ("sysrq", 0x2C, 0xB7),
    // numpad
    ("num0", 0x60, 0x52),
    ("num1", 0x61, 0x4F),
    ("num2", 0x62, 0x50),
    ("num3", 0x63, 0x51),
    ("num4", 0x64, 0x4B),
    ("num5", 0x65, 0x4C),
    ("num6", 0x66, 0x4D),
    ("num7", 0x67, 0x47),
    ("num8", 0x68, 0x48),
    ("num9", 0x69, 0x49),
    ("nummul", 0x6A, 0x37),
    ("numadd", 0x6B, 0x4E),
    ("numsub", 0x6D, 0x4A),
    ("numdec", 0x6E, 0x53),
    ("numdiv", 0x6F, 0xB5),
    ("numenter", 0x0D, 0x9C),
];

impl Key {
    /// Key from a VK code; DIK filled from the table (0 if unknown).
    pub fn from_vk(vk: u8) -> Key {
        let dik = KEY_TABLE.iter().find(|e| e.1 == vk).map_or(0, |e| e.2);
        Key { vk, dik }
    }

    /// Key from a DIK code; VK filled from the table (0 if unknown).
    pub fn from_dik(dik: u8) -> Key {
        let vk = KEY_TABLE.iter().find(|e| e.2 == dik).map_or(0, |e| e.1);
        Key { vk, dik }
    }

    /// Key by table name (case-insensitive).
    pub fn by_name(name: &str) -> Option<Key> {
        let lower = name.to_ascii_lowercase();
        KEY_TABLE
            .iter()
            .find(|e| e.0 == lower)
            .map(|e| Key { vk: e.1, dik: e.2 })
    }

    /// Parse `name`, `vk:<n>` or `dik:<n>` (`<n>` decimal or `0x` hex, 1..=255).
    pub fn parse(s: &str) -> Result<Key, ParseError> {
        let lower = s.to_ascii_lowercase();
        if let Some(n) = lower.strip_prefix("vk:") {
            return Ok(Key::from_vk(parse_code(n, s)?));
        }
        if let Some(n) = lower.strip_prefix("dik:") {
            return Ok(Key::from_dik(parse_code(n, s)?));
        }
        Key::by_name(&lower).ok_or_else(|| ParseError::new(format!("unknown key '{s}'")))
    }

    /// Canonical table name, if this exact (vk, dik) pair is in the table.
    pub fn name(&self) -> Option<&'static str> {
        KEY_TABLE
            .iter()
            .find(|e| e.1 == self.vk && e.2 == self.dik)
            .map(|e| e.0)
    }

    /// Set-1 scan code (without the E0 prefix flag).
    pub fn scan_code(&self) -> u8 {
        self.dik & 0x7F
    }

    /// True for E0-extended keys (arrows, right ctrl/alt, navigation block, ...).
    pub fn extended(&self) -> bool {
        self.dik & 0x80 != 0
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name() {
            Some(n) => f.write_str(n),
            None if self.vk != 0 => write!(f, "vk:{}", self.vk),
            None => write!(f, "dik:{}", self.dik),
        }
    }
}

fn parse_number(s: &str) -> Option<u64> {
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(h, 16).ok()
    } else {
        s.parse::<u64>().ok()
    }
}

fn parse_code(n: &str, orig: &str) -> Result<u8, ParseError> {
    match parse_number(n) {
        Some(v) if (1..=255).contains(&v) => Ok(v as u8),
        _ => Err(ParseError::new(format!("bad key code '{orig}' (1..255)"))),
    }
}

// ---------------------------------------------------------------------------------------------
// Commands

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Mode(Mode),
    Move { x: i32, y: i32 },
    Down(Button),
    Up(Button),
    Click { button: Button, hold_ms: u32 },
    KeyDown(Key),
    KeyUp(Key),
    Tap { key: Key, hold_ms: u32 },
    Wake,
    State,
    /// Restore all hooks and the window proc (the DLL stays loaded, pass-through).
    Detach,
    /// Re-enable hooks after `detach` (extension: re-injecting does not re-run DllMain).
    Attach,
    /// Per-game option (extension): `set <name> <value>`.
    Set { name: String, value: String },
    /// One Unicode character as WM_CHAR (extension): `char U+XXXX`. No key state changes.
    Char(char),
    /// Mouse wheel (extension): `wheel <delta> [h]`. ±120 per notch; positive = away from the
    /// user (vertical) or to the right (horizontal).
    Wheel { delta: i32, horizontal: bool },
    /// Give the foreground back (extension): `focus_to <hex hwnd>`. If this process owns the
    /// real foreground window, activate `hwnd` (a window of another process); reply
    /// `ok gave=1` or `ok gave=0`. Older hooks answer `err unknown command`.
    FocusTo(u64),
    /// Game coordinates (extension) for games that read DirectInput mouse motion: `map` queries
    /// the mapping, `map off` drops it, `map <game_w> <game_h> [gain_percent]` sets the game's
    /// logical size (e.g. 640 480; the picture may be stretched into a bigger window) and the
    /// game's mouse speed (100 = one unit of motion moves its cursor one game pixel).
    Map(Option<GameMap>),
    MapOff,
    /// Move the virtual cursor to a point in GAME pixels (extension; needs `map`).
    GMove { x: i32, y: i32 },
    /// Where the game's cursor is, in game pixels, as far as winseat fed it (extension).
    GCursor,
    /// Tell the hook where the game's cursor really is (extension), e.g. read by a game script.
    GSync { x: i32, y: i32 },
}

/// `map <game_w> <game_h> [gain_percent]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GameMap {
    pub w: i32,
    pub h: i32,
    pub gain_pct: u32,
}

/// Parse a window handle in hex (`0x` prefix optional), non-zero.
fn parse_hwnd(s: &str) -> Result<u64, ParseError> {
    let hex = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    match u64::from_str_radix(hex, 16) {
        Ok(v) if v != 0 && !hex.starts_with('+') => Ok(v),
        _ => Err(ParseError::new(format!("bad hwnd '{s}' (non-zero hex)"))),
    }
}

/// Parse `U+XXXX` (1..6 hex digits, case-insensitive prefix): a Unicode scalar value
/// 1..=0x10FFFF that is not a surrogate.
pub fn parse_code_point(s: &str) -> Result<char, ParseError> {
    let bad = || ParseError::new(format!("bad code point '{s}' (U+0001..U+10FFFF, no surrogates)"));
    let hex = s.strip_prefix("U+").or_else(|| s.strip_prefix("u+")).ok_or_else(bad)?;
    if hex.is_empty() || hex.len() > 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad());
    }
    let v = u32::from_str_radix(hex, 16).map_err(|_| bad())?;
    if v == 0 {
        return Err(bad());
    }
    char::from_u32(v).ok_or_else(bad)
}

fn arg<'a>(args: &[&'a str], i: usize, what: &str) -> Result<&'a str, ParseError> {
    args.get(i)
        .copied()
        .ok_or_else(|| ParseError::new(format!("missing {what}")))
}

fn max_args(cmd: &str, args: &[&str], n: usize) -> Result<(), ParseError> {
    if args.len() > n {
        Err(ParseError::new(format!("too many arguments for '{cmd}'")))
    } else {
        Ok(())
    }
}

fn parse_i32(s: &str, what: &str) -> Result<i32, ParseError> {
    s.parse::<i32>()
        .map_err(|_| ParseError::new(format!("bad {what} '{s}'")))
}

fn parse_hold(args: &[&str], i: usize) -> Result<u32, ParseError> {
    match args.get(i) {
        None => Ok(DEFAULT_HOLD_MS),
        Some(s) => match parse_number(s) {
            Some(v) if v <= MAX_HOLD_MS as u64 => Ok(v as u32),
            _ => Err(ParseError::new(format!(
                "bad hold_ms '{s}' (0..{MAX_HOLD_MS})"
            ))),
        },
    }
}

fn parse_button(args: &[&str]) -> Result<Button, ParseError> {
    let s = arg(args, 0, "button")?;
    Button::parse(s).ok_or_else(|| ParseError::new(format!("bad button '{s}'")))
}

/// Parse one command line. Text after `#` is a comment; surrounding whitespace is ignored.
pub fn parse(line: &str) -> Result<Command, ParseError> {
    let line = match line.find('#') {
        Some(i) => &line[..i],
        None => line,
    };
    let mut it = line.split_whitespace();
    let name = it
        .next()
        .ok_or_else(|| ParseError::new("empty command"))?
        .to_ascii_lowercase();
    let args: Vec<&str> = it.collect();
    let n = name.as_str();
    let cmd = match n {
        "mode" => {
            max_args(n, &args, 1)?;
            let s = arg(&args, 0, "mode")?;
            Command::Mode(
                Mode::parse(s).ok_or_else(|| ParseError::new(format!("bad mode '{s}'")))?,
            )
        }
        "move" => {
            max_args(n, &args, 2)?;
            Command::Move {
                x: parse_i32(arg(&args, 0, "x")?, "x")?,
                y: parse_i32(arg(&args, 1, "y")?, "y")?,
            }
        }
        "down" => {
            max_args(n, &args, 1)?;
            Command::Down(parse_button(&args)?)
        }
        "up" => {
            max_args(n, &args, 1)?;
            Command::Up(parse_button(&args)?)
        }
        "click" | "gclick" => {
            max_args(n, &args, 2)?;
            Command::Click {
                button: parse_button(&args)?,
                hold_ms: parse_hold(&args, 1)?,
            }
        }
        "key_down" | "keydown" => {
            max_args(n, &args, 1)?;
            Command::KeyDown(Key::parse(arg(&args, 0, "key")?)?)
        }
        "key_up" | "keyup" => {
            max_args(n, &args, 1)?;
            Command::KeyUp(Key::parse(arg(&args, 0, "key")?)?)
        }
        "tap" => {
            max_args(n, &args, 2)?;
            Command::Tap {
                key: Key::parse(arg(&args, 0, "key")?)?,
                hold_ms: parse_hold(&args, 1)?,
            }
        }
        "wake" => {
            max_args(n, &args, 0)?;
            Command::Wake
        }
        "map" => {
            max_args(n, &args, 3)?;
            match args.as_slice() {
                [] => Command::Map(None),
                [off] if off.eq_ignore_ascii_case("off") => Command::MapOff,
                [w, h, rest @ ..] => {
                    let w = parse_i32(w, "game_w")?;
                    let h = parse_i32(h, "game_h")?;
                    if !(16..=16384).contains(&w) || !(16..=16384).contains(&h) {
                        return Err(ParseError::new("game size must be 16..16384"));
                    }
                    let gain_pct = match rest.first() {
                        None => 100,
                        Some(g) => match g.parse::<u32>() {
                            Ok(v) if (10..=1000).contains(&v) => v,
                            _ => return Err(ParseError::new(format!("bad gain_percent '{g}' (10..1000)"))),
                        },
                    };
                    Command::Map(Some(GameMap { w, h, gain_pct }))
                }
                _ => return Err(ParseError::new("map: give nothing, 'off', or <game_w> <game_h> [gain_percent]")),
            }
        }
        "gmove" => {
            max_args(n, &args, 2)?;
            Command::GMove { x: parse_i32(arg(&args, 0, "x")?, "x")?, y: parse_i32(arg(&args, 1, "y")?, "y")? }
        }
        "gcursor" => {
            max_args(n, &args, 0)?;
            Command::GCursor
        }
        "gsync" => {
            max_args(n, &args, 2)?;
            Command::GSync { x: parse_i32(arg(&args, 0, "x")?, "x")?, y: parse_i32(arg(&args, 1, "y")?, "y")? }
        }
        "state" => {
            max_args(n, &args, 0)?;
            Command::State
        }
        "detach" => {
            max_args(n, &args, 0)?;
            Command::Detach
        }
        "attach" => {
            max_args(n, &args, 0)?;
            Command::Attach
        }
        "set" => {
            max_args(n, &args, 2)?;
            Command::Set {
                name: arg(&args, 0, "option name")?.to_ascii_lowercase(),
                value: arg(&args, 1, "option value")?.to_string(),
            }
        }
        "char" => {
            max_args(n, &args, 1)?;
            Command::Char(parse_code_point(arg(&args, 0, "code point")?)?)
        }
        "wheel" => {
            max_args(n, &args, 2)?;
            let delta = parse_i32(arg(&args, 0, "delta")?, "delta")?;
            let horizontal = match args.get(1) {
                None => false,
                Some(s) if s.eq_ignore_ascii_case("h") => true,
                Some(s) => return Err(ParseError::new(format!("bad wheel axis '{s}' (only 'h')"))),
            };
            Command::Wheel { delta, horizontal }
        }
        "focus_to" => {
            max_args(n, &args, 1)?;
            Command::FocusTo(parse_hwnd(arg(&args, 0, "hwnd")?)?)
        }
        other => return Err(ParseError::new(format!("unknown command '{other}'"))),
    };
    Ok(cmd)
}

impl fmt::Display for Command {
    /// Formats the command as a protocol line (without the trailing `\n`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Command::Mode(m) => write!(f, "mode {m}"),
            Command::Map(None) => write!(f, "map"),
            Command::Map(Some(m)) => write!(f, "map {} {} {}", m.w, m.h, m.gain_pct),
            Command::MapOff => write!(f, "map off"),
            Command::GMove { x, y } => write!(f, "gmove {x} {y}"),
            Command::GCursor => write!(f, "gcursor"),
            Command::GSync { x, y } => write!(f, "gsync {x} {y}"),
            Command::Move { x, y } => write!(f, "move {x} {y}"),
            Command::Down(b) => write!(f, "down {b}"),
            Command::Up(b) => write!(f, "up {b}"),
            Command::Click { button, hold_ms } => write!(f, "click {button} {hold_ms}"),
            Command::KeyDown(k) => write!(f, "key_down {k}"),
            Command::KeyUp(k) => write!(f, "key_up {k}"),
            Command::Tap { key, hold_ms } => write!(f, "tap {key} {hold_ms}"),
            Command::Wake => f.write_str("wake"),
            Command::State => f.write_str("state"),
            Command::Detach => f.write_str("detach"),
            Command::Attach => f.write_str("attach"),
            Command::Set { name, value } => write!(f, "set {name} {value}"),
            Command::Char(c) => write!(f, "char U+{:04X}", *c as u32),
            Command::Wheel { delta, horizontal: false } => write!(f, "wheel {delta}"),
            Command::Wheel { delta, horizontal: true } => write!(f, "wheel {delta} h"),
            Command::FocusTo(h) => write!(f, "focus_to {h:#x}"),
        }
    }
}

/// Parse an option value: `1/0`, `on/off`, `true/false`, `yes/no`.
pub fn parse_bool(s: &str) -> Option<bool> {
    match s.to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Replies

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Ok(Option<String>),
    Err(String),
}

fn one_line(s: &str) -> String {
    s.replace(['\r', '\n'], " ").trim().to_string()
}

impl Reply {
    pub fn ok() -> Reply {
        Reply::Ok(None)
    }

    pub fn ok_with(data: impl Into<String>) -> Reply {
        Reply::Ok(Some(data.into()))
    }

    pub fn err(reason: impl Into<String>) -> Reply {
        Reply::Err(reason.into())
    }

    pub fn is_ok(&self) -> bool {
        matches!(self, Reply::Ok(_))
    }

    /// Parse a reply line (`ok`, `ok <data>`, `err <reason>`).
    pub fn parse(line: &str) -> Result<Reply, ParseError> {
        let line = line.trim();
        let (head, rest) = match line.split_once(char::is_whitespace) {
            Some((h, r)) => (h, r.trim()),
            None => (line, ""),
        };
        match head {
            "ok" if rest.is_empty() => Ok(Reply::Ok(None)),
            "ok" => Ok(Reply::Ok(Some(rest.to_string()))),
            "err" => Ok(Reply::Err(rest.to_string())),
            _ => Err(ParseError::new(format!("bad reply '{line}'"))),
        }
    }
}

impl fmt::Display for Reply {
    /// Formats the reply as a protocol line (without the trailing `\n`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reply::Ok(None) => f.write_str("ok"),
            Reply::Ok(Some(d)) => {
                let d = one_line(d);
                if d.is_empty() {
                    f.write_str("ok")
                } else {
                    write!(f, "ok {d}")
                }
            }
            Reply::Err(r) => write!(f, "err {}", one_line(r)),
        }
    }
}

/// Data of the `state` reply:
/// `mode=<m> x=<x> y=<y> buttons=<bits> focus_lock=<0|1> hwnd=<hex> clients=<n>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateInfo {
    pub mode: Mode,
    pub x: i32,
    pub y: i32,
    pub buttons: u8,
    /// 1 while the game is being fed virtual input and faked focus (effective bot).
    pub focus_lock: bool,
    pub hwnd: u64,
    /// Pipe clients connected to the hook, the asking one included. 0 = not reported (an older
    /// hook; also left out of the text then).
    pub clients: u32,
}

impl fmt::Display for StateInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "mode={} x={} y={} buttons={} focus_lock={} hwnd={:#x}",
            self.mode,
            self.x,
            self.y,
            self.buttons,
            self.focus_lock as u8,
            self.hwnd
        )?;
        if self.clients > 0 {
            write!(f, " clients={}", self.clients)?;
        }
        Ok(())
    }
}

impl StateInfo {
    /// Parse the data part of a `state` reply. Unknown keys are ignored.
    pub fn parse(data: &str) -> Result<StateInfo, ParseError> {
        let mut st = StateInfo {
            mode: Mode::Auto,
            x: 0,
            y: 0,
            buttons: 0,
            focus_lock: false,
            hwnd: 0,
            clients: 0,
        };
        for kv in data.split_whitespace() {
            let Some((k, v)) = kv.split_once('=') else {
                continue;
            };
            let bad = || ParseError::new(format!("bad state field '{kv}'"));
            match k {
                "mode" => st.mode = Mode::parse(v).ok_or_else(bad)?,
                "x" => st.x = v.parse().map_err(|_| bad())?,
                "y" => st.y = v.parse().map_err(|_| bad())?,
                "buttons" => st.buttons = v.parse().map_err(|_| bad())?,
                "focus_lock" => st.focus_lock = v == "1",
                "hwnd" => st.hwnd = parse_number(v).ok_or_else(bad)?,
                "clients" => st.clients = v.parse().map_err(|_| bad())?,
                _ => {}
            }
        }
        Ok(st)
    }
}

// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_name_format() {
        assert_eq!(pipe_name(1234), r"\\.\pipe\winseat-1234");
    }

    #[test]
    fn parse_basic_commands() {
        assert_eq!(parse("mode bot").unwrap(), Command::Mode(Mode::Bot));
        assert_eq!(parse("MODE Human").unwrap(), Command::Mode(Mode::Human));
        assert_eq!(parse("mode auto").unwrap(), Command::Mode(Mode::Auto));
        assert_eq!(parse("move 10 -20").unwrap(), Command::Move { x: 10, y: -20 });
        assert_eq!(parse("down left").unwrap(), Command::Down(Button::Left));
        assert_eq!(parse("up middle").unwrap(), Command::Up(Button::Middle));
        assert_eq!(parse("wake").unwrap(), Command::Wake);
        assert_eq!(parse("state").unwrap(), Command::State);
        assert_eq!(parse("detach").unwrap(), Command::Detach);
        assert_eq!(parse("attach").unwrap(), Command::Attach);
        assert_eq!(
            parse("set post_char 0").unwrap(),
            Command::Set { name: "post_char".into(), value: "0".into() }
        );
    }

    #[test]
    fn parse_holds() {
        assert_eq!(
            parse("click left").unwrap(),
            Command::Click { button: Button::Left, hold_ms: DEFAULT_HOLD_MS }
        );
        assert_eq!(
            parse("click right 300").unwrap(),
            Command::Click { button: Button::Right, hold_ms: 300 }
        );
        assert_eq!(
            parse("tap i").unwrap(),
            Command::Tap { key: Key { vk: 0x49, dik: 0x17 }, hold_ms: DEFAULT_HOLD_MS }
        );
        assert_eq!(
            parse("tap enter 50").unwrap(),
            Command::Tap { key: Key { vk: 0x0D, dik: 0x1C }, hold_ms: 50 }
        );
        assert!(parse("click left 999999").is_err());
        assert!(parse("tap a -1").is_err());
    }

    #[test]
    fn parse_whitespace_and_comments() {
        assert_eq!(parse("  move   1 2  \r\n").unwrap(), Command::Move { x: 1, y: 2 });
        assert_eq!(parse("wake # unpause").unwrap(), Command::Wake);
    }

    #[test]
    fn parse_errors() {
        assert!(parse("").is_err());
        assert!(parse("   ").is_err());
        assert!(parse("# only comment").is_err());
        assert!(parse("jump").is_err());
        assert!(parse("mode fast").is_err());
        assert!(parse("move 1").is_err());
        assert!(parse("move a b").is_err());
        assert!(parse("move 1 2 3").is_err());
        assert!(parse("down").is_err());
        assert!(parse("down nose").is_err());
        assert!(parse("key_down").is_err());
        assert!(parse("key_down nokey").is_err());
        assert!(parse("state now").is_err());
        assert!(parse("set x").is_err());
    }

    #[test]
    fn key_names() {
        assert_eq!(Key::parse("a").unwrap(), Key { vk: 0x41, dik: 0x1E });
        assert_eq!(Key::parse("Z").unwrap(), Key { vk: 0x5A, dik: 0x2C });
        assert_eq!(Key::parse("0").unwrap(), Key { vk: 0x30, dik: 0x0B });
        assert_eq!(Key::parse("f12").unwrap(), Key { vk: 0x7B, dik: 0x58 });
        assert_eq!(Key::parse("esc").unwrap(), Key { vk: 0x1B, dik: 0x01 });
        assert_eq!(Key::parse("escape").unwrap(), Key::parse("esc").unwrap());
        assert_eq!(Key::parse("up").unwrap(), Key { vk: 0x26, dik: 0xC8 });
        assert_eq!(Key::parse("home").unwrap(), Key { vk: 0x24, dik: 0xC7 });
        assert_eq!(Key::parse("shift").unwrap(), Key { vk: 0x10, dik: 0x2A });
        assert!(Key::parse("up").unwrap().extended());
        assert!(!Key::parse("a").unwrap().extended());
        assert_eq!(Key::parse("up").unwrap().scan_code(), 0x48);
    }

    #[test]
    fn key_codes() {
        assert_eq!(Key::parse("vk:65").unwrap(), Key { vk: 0x41, dik: 0x1E });
        assert_eq!(Key::parse("VK:0x41").unwrap(), Key { vk: 0x41, dik: 0x1E });
        assert_eq!(Key::parse("dik:0x17").unwrap(), Key { vk: 0x49, dik: 0x17 });
        assert_eq!(Key::parse("dik:200").unwrap(), Key { vk: 0x26, dik: 0xC8 });
        // codes without a table entry keep the other code at 0
        assert_eq!(Key::parse("vk:0xE9").unwrap(), Key { vk: 0xE9, dik: 0 });
        assert_eq!(Key::parse("dik:0x70").unwrap(), Key { vk: 0, dik: 0x70 });
        assert!(Key::parse("vk:0").is_err());
        assert!(Key::parse("vk:256").is_err());
        assert!(Key::parse("dik:x").is_err());
    }

    #[test]
    fn key_table_is_consistent() {
        for (i, a) in KEY_TABLE.iter().enumerate() {
            assert_eq!(a.0, a.0.to_ascii_lowercase(), "names are lowercase");
            assert!(a.1 != 0 && a.2 != 0, "{} has zero code", a.0);
            for b in &KEY_TABLE[i + 1..] {
                assert_ne!(a.0, b.0, "duplicate name {}", a.0);
            }
        }
    }

    #[test]
    fn key_display_round_trip() {
        for e in KEY_TABLE {
            let k = Key { vk: e.1, dik: e.2 };
            assert_eq!(Key::parse(&k.to_string()).unwrap(), k, "{}", e.0);
        }
        assert_eq!(Key { vk: 0xE9, dik: 0 }.to_string(), "vk:233");
        assert_eq!(Key { vk: 0, dik: 0x70 }.to_string(), "dik:112");
    }

    #[test]
    fn command_round_trip() {
        let cmds = [
            Command::Mode(Mode::Bot),
            Command::Move { x: -5, y: 700 },
            Command::Down(Button::Right),
            Command::Up(Button::Left),
            Command::Click { button: Button::Middle, hold_ms: 10 },
            Command::KeyDown(Key::parse("ctrl").unwrap()),
            Command::KeyUp(Key::parse("vk:0xE9").unwrap()),
            Command::Tap { key: Key::parse("space").unwrap(), hold_ms: 120 },
            Command::Wake,
            Command::State,
            Command::Detach,
            Command::Attach,
            Command::Set { name: "post_char".into(), value: "off".into() },
            Command::Char('a'),
            Command::Char('ש'),
            Command::Char('Ж'),
            Command::Char('\u{1F600}'),
            Command::Char('\u{10FFFF}'),
            Command::Wheel { delta: 120, horizontal: false },
            Command::Wheel { delta: -240, horizontal: true },
            Command::FocusTo(0x1a2b),
            Command::FocusTo(u64::MAX),
        ];
        for c in cmds {
            assert_eq!(parse(&c.to_string()).unwrap(), c, "{c}");
        }
    }

    #[test]
    fn parse_char() {
        assert_eq!(parse("char U+05E9").unwrap(), Command::Char('ש'));
        assert_eq!(parse("CHAR u+5e9").unwrap(), Command::Char('ש'));
        assert_eq!(parse("char U+0041").unwrap(), Command::Char('A'));
        assert_eq!(parse("char U+1F600").unwrap(), Command::Char('\u{1F600}'));
        assert_eq!(parse("char U+10FFFF").unwrap(), Command::Char('\u{10FFFF}'));
        assert_eq!(Command::Char('ש').to_string(), "char U+05E9");
        assert_eq!(Command::Char('\u{1F600}').to_string(), "char U+1F600");
        assert_eq!(Command::Char('a').to_string(), "char U+0061");
        for bad in [
            "char", "char 41", "char U+", "char U+0", "char U+0000", "char U+D800", "char U+DFFF",
            "char U+110000", "char U+1000000", "char U+12G4", "char U++41", "char U+-41",
            "char U+41 U+42", "char a",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn parse_wheel() {
        assert_eq!(parse("wheel 120").unwrap(), Command::Wheel { delta: 120, horizontal: false });
        assert_eq!(parse("wheel -360 h").unwrap(), Command::Wheel { delta: -360, horizontal: true });
        assert_eq!(parse("WHEEL 1 H").unwrap(), Command::Wheel { delta: 1, horizontal: true });
        assert_eq!(Command::Wheel { delta: -120, horizontal: false }.to_string(), "wheel -120");
        assert_eq!(Command::Wheel { delta: 240, horizontal: true }.to_string(), "wheel 240 h");
        for bad in ["wheel", "wheel x", "wheel 1.5", "wheel 120 v", "wheel 120 h h", "wheel 99999999999"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn parse_focus_to() {
        assert_eq!(parse("focus_to 0x1a2b").unwrap(), Command::FocusTo(0x1a2b));
        assert_eq!(parse("FOCUS_TO 0X1A2B").unwrap(), Command::FocusTo(0x1a2b));
        assert_eq!(parse("focus_to 1a2b").unwrap(), Command::FocusTo(0x1a2b));
        assert_eq!(parse("focus_to 10").unwrap(), Command::FocusTo(0x10));
        assert_eq!(Command::FocusTo(0x1a2b).to_string(), "focus_to 0x1a2b");
        for bad in [
            "focus_to", "focus_to 0", "focus_to 0x0", "focus_to 0x", "focus_to xyz", "focus_to -1",
            "focus_to +1", "focus_to 0x+1", "focus_to 1 2", "focus_to 0x10000000000000000",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn replies() {
        assert_eq!(Reply::ok().to_string(), "ok");
        assert_eq!(Reply::ok_with("x=1").to_string(), "ok x=1");
        assert_eq!(Reply::err("no window").to_string(), "err no window");
        assert_eq!(Reply::err("a\nb").to_string(), "err a b");
        assert_eq!(Reply::parse("ok").unwrap(), Reply::ok());
        assert_eq!(Reply::parse("ok x=1 y=2\n").unwrap(), Reply::ok_with("x=1 y=2"));
        assert_eq!(Reply::parse("err bad key").unwrap(), Reply::err("bad key"));
        assert!(Reply::parse("maybe").is_err());
    }

    #[test]
    fn state_info_round_trip() {
        let s = StateInfo {
            mode: Mode::Auto,
            x: 12,
            y: -3,
            buttons: 5,
            focus_lock: true,
            hwnd: 0x1a2b,
            clients: 0,
        };
        let text = s.to_string();
        assert_eq!(text, "mode=auto x=12 y=-3 buttons=5 focus_lock=1 hwnd=0x1a2b");
        assert_eq!(StateInfo::parse(&text).unwrap(), s);
        // The client count (newer hooks); older text without it parses as 0.
        let two = StateInfo { clients: 2, ..s };
        let text = two.to_string();
        assert_eq!(text, "mode=auto x=12 y=-3 buttons=5 focus_lock=1 hwnd=0x1a2b clients=2");
        assert_eq!(StateInfo::parse(&text).unwrap(), two);
        assert!(StateInfo::parse("mode=bot clients=x").is_err());
        assert_eq!(StateInfo::parse("mode=bot future=1").unwrap().clients, 0);
    }

    #[test]
    fn bools() {
        assert_eq!(parse_bool("on"), Some(true));
        assert_eq!(parse_bool("0"), Some(false));
        assert_eq!(parse_bool("maybe"), None);
    }

    #[test]
    fn game_coordinate_commands() {
        assert_eq!(parse("map").unwrap(), Command::Map(None));
        assert_eq!(parse("map off").unwrap(), Command::MapOff);
        assert_eq!(parse("map 640 480").unwrap(), Command::Map(Some(GameMap { w: 640, h: 480, gain_pct: 100 })));
        assert_eq!(parse("map 640 480 150").unwrap(), Command::Map(Some(GameMap { w: 640, h: 480, gain_pct: 150 })));
        assert!(parse("map 640").is_err());
        assert!(parse("map 0 480").is_err());
        assert!(parse("map 640 480 5").is_err());
        assert_eq!(parse("gmove 320 240").unwrap(), Command::GMove { x: 320, y: 240 });
        assert_eq!(parse("gcursor").unwrap(), Command::GCursor);
        assert_eq!(parse("gsync 1 2").unwrap(), Command::GSync { x: 1, y: 2 });
        assert_eq!(parse("gclick left 50").unwrap(), Command::Click { button: Button::Left, hold_ms: 50 });
        for c in ["map", "map off", "map 640 480 150", "gmove 3 4", "gcursor", "gsync 5 6"] {
            assert_eq!(parse(c).unwrap().to_string(), c);
        }
    }
}
