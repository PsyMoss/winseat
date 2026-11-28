//! Our key names (winseat_proto::KEY_TABLE) → macOS virtual key codes (`kVK_*`, ANSI positions)
//! and modifier flags (`kCGEventFlagMask*`).

use anyhow::Result;
use winseat_proto::Key;

use crate::error::{Code, coded};

pub const FLAG_SHIFT: u64 = 0x0002_0000;
pub const FLAG_CONTROL: u64 = 0x0004_0000;
pub const FLAG_ALT: u64 = 0x0008_0000;
pub const FLAG_COMMAND: u64 = 0x0010_0000;

/// kVK_Return / kVK_Tab: typed as keys without a text override.
pub const RETURN: u16 = 36;
pub const TAB: u16 = 48;

/// (canonical key table name, kVK code). Aliases (`escape`, `cmd`, …) resolve to their canonical
/// name through `Key::name()`. Keys a Mac keyboard lacks map to its usual stand-ins: Insert →
/// Help, PrintScreen/ScrollLock/Pause → F13/F14/F15, NumLock → keypad Clear, Apps → ContextualMenu.
pub const KEYCODES: &[(&str, u16)] = &[
    ("a", 0), ("s", 1), ("d", 2), ("f", 3), ("h", 4), ("g", 5), ("z", 6), ("x", 7), ("c", 8),
    ("v", 9), ("b", 11), ("q", 12), ("w", 13), ("e", 14), ("r", 15), ("y", 16), ("t", 17),
    ("o", 31), ("u", 32), ("i", 34), ("p", 35), ("l", 37), ("j", 38), ("k", 40), ("n", 45),
    ("m", 46),
    ("1", 18), ("2", 19), ("3", 20), ("4", 21), ("6", 22), ("5", 23), ("9", 25), ("7", 26),
    ("8", 28), ("0", 29),
    ("f1", 122), ("f2", 120), ("f3", 99), ("f4", 118), ("f5", 96), ("f6", 97), ("f7", 98),
    ("f8", 100), ("f9", 101), ("f10", 109), ("f11", 103), ("f12", 111),
    ("esc", 53), ("enter", RETURN), ("space", 49), ("tab", TAB), ("backspace", 51),
    ("minus", 27), ("equals", 24), ("lbracket", 33), ("rbracket", 30), ("semicolon", 41),
    ("apostrophe", 39), ("grave", 50), ("backslash", 42), ("comma", 43), ("period", 47),
    ("slash", 44),
    ("shift", 56), ("lshift", 56), ("rshift", 60),
    ("ctrl", 59), ("lctrl", 59), ("rctrl", 62),
    ("alt", 58), ("lalt", 58), ("ralt", 61),
    ("lwin", 55), ("rwin", 54), ("apps", 110),
    ("capslock", 57), ("numlock", 71), ("scrolllock", 107),
    ("up", 126), ("down", 125), ("left", 123), ("right", 124),
    ("home", 115), ("end", 119), ("pageup", 116), ("pagedown", 121),
    ("insert", 114), ("delete", 117), ("pause", 113), ("printscreen", 105),
    ("num0", 82), ("num1", 83), ("num2", 84), ("num3", 85), ("num4", 86), ("num5", 87),
    ("num6", 88), ("num7", 89), ("num8", 91), ("num9", 92),
    ("nummul", 67), ("numadd", 69), ("numsub", 78), ("numdec", 65), ("numdiv", 75),
    ("numenter", 76),
];

/// kVK code for `key`. Keys without a table name (`vk:`/`dik:` codes we have no name for)
/// cannot be sent on macOS: code `unsupported`.
pub fn keycode(key: Key) -> Result<u16> {
    let name = key.name().ok_or_else(|| {
        coded(Code::Unsupported, format!("key {key} has no name; on macOS only named keys can be sent (see the key table)"))
    })?;
    KEYCODES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, c)| *c)
        .ok_or_else(|| coded(Code::Unsupported, format!("key {name} has no macOS key code")))
}

/// Event flag of a modifier key (Shift, Control, Option, Command), None for other keys.
pub fn modifier_flag(key: Key) -> Option<u64> {
    match key.name()? {
        "shift" | "lshift" | "rshift" => Some(FLAG_SHIFT),
        "ctrl" | "lctrl" | "rctrl" => Some(FLAG_CONTROL),
        "alt" | "lalt" | "ralt" => Some(FLAG_ALT),
        "lwin" | "rwin" => Some(FLAG_COMMAND),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(name: &str) -> Key {
        Key::by_name(name).unwrap()
    }

    #[test]
    fn every_key_name_has_a_keycode() {
        for (name, vk, dik) in winseat_proto::KEY_TABLE {
            keycode(Key { vk: *vk, dik: *dik }).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
        for (i, (a, _)) in KEYCODES.iter().enumerate() {
            assert!(KEYCODES[i + 1..].iter().all(|(b, _)| a != b), "duplicate {a}");
        }
    }

    #[test]
    fn codes_and_flags() {
        assert_eq!(keycode(k("a")).unwrap(), 0);
        assert_eq!(keycode(k("return")).unwrap(), 36);
        assert_eq!(keycode(k("escape")).unwrap(), 53);
        assert_eq!(keycode(k("left")).unwrap(), 123);
        assert_eq!(keycode(k("up")).unwrap(), 126);
        assert_eq!(keycode(k("f1")).unwrap(), 122);
        assert_eq!(keycode(k("cmd")).unwrap(), 55);
        assert_eq!(keycode(k("option")).unwrap(), 58);
        assert_eq!(keycode(Key::parse("vk:0x41").unwrap()).unwrap(), 0);
        let e = keycode(Key::parse("vk:0xE9").unwrap()).unwrap_err();
        assert_eq!(crate::error::code_of(&e), Code::Unsupported);
        assert_eq!(modifier_flag(k("cmd")), Some(FLAG_COMMAND));
        assert_eq!(modifier_flag(k("command")), Some(FLAG_COMMAND));
        assert_eq!(modifier_flag(k("rshift")), Some(FLAG_SHIFT));
        assert_eq!(modifier_flag(k("ctrl")), Some(FLAG_CONTROL));
        assert_eq!(modifier_flag(k("option")), Some(FLAG_ALT));
        assert_eq!(modifier_flag(k("a")), None);
    }
}
