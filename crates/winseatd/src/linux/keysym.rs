//! Our key names (winseat_proto::KEY_TABLE) → xkb keysym names for `wtype`, the `wtype`
//! argument lists for taps, combos and holds, and `type_text` segments.
//!
//! Modifier keys are sent both as a modifier (`-M shift` … `-m shift`, what apps read as the
//! modifier state) and as the key itself (`-P Shift_L` … `-p Shift_L`, for apps that watch raw
//! key presses).

use anyhow::Result;
use winseat_proto::Key;

use crate::error::{Code, coded};

/// (key table name, xkb keysym name). Covers every name in `winseat_proto::KEY_TABLE`.
pub const KEYSYMS: &[(&str, &str)] = &[
    ("a", "a"), ("b", "b"), ("c", "c"), ("d", "d"), ("e", "e"), ("f", "f"), ("g", "g"),
    ("h", "h"), ("i", "i"), ("j", "j"), ("k", "k"), ("l", "l"), ("m", "m"), ("n", "n"),
    ("o", "o"), ("p", "p"), ("q", "q"), ("r", "r"), ("s", "s"), ("t", "t"), ("u", "u"),
    ("v", "v"), ("w", "w"), ("x", "x"), ("y", "y"), ("z", "z"),
    ("1", "1"), ("2", "2"), ("3", "3"), ("4", "4"), ("5", "5"),
    ("6", "6"), ("7", "7"), ("8", "8"), ("9", "9"), ("0", "0"),
    ("f1", "F1"), ("f2", "F2"), ("f3", "F3"), ("f4", "F4"), ("f5", "F5"), ("f6", "F6"),
    ("f7", "F7"), ("f8", "F8"), ("f9", "F9"), ("f10", "F10"), ("f11", "F11"), ("f12", "F12"),
    ("esc", "Escape"), ("escape", "Escape"),
    ("enter", "Return"), ("return", "Return"),
    ("space", "space"), ("tab", "Tab"),
    ("backspace", "BackSpace"), ("bksp", "BackSpace"),
    ("minus", "minus"), ("-", "minus"),
    ("equals", "equal"), ("=", "equal"),
    ("lbracket", "bracketleft"), ("[", "bracketleft"),
    ("rbracket", "bracketright"), ("]", "bracketright"),
    ("semicolon", "semicolon"), (";", "semicolon"),
    ("apostrophe", "apostrophe"), ("quote", "apostrophe"), ("'", "apostrophe"),
    ("grave", "grave"), ("backquote", "grave"), ("`", "grave"),
    ("backslash", "backslash"), ("\\", "backslash"),
    ("comma", "comma"), (",", "comma"),
    ("period", "period"), (".", "period"),
    ("slash", "slash"), ("/", "slash"),
    ("shift", "Shift_L"), ("lshift", "Shift_L"), ("rshift", "Shift_R"),
    ("ctrl", "Control_L"), ("control", "Control_L"), ("lctrl", "Control_L"), ("rctrl", "Control_R"),
    ("alt", "Alt_L"), ("lalt", "Alt_L"), ("ralt", "Alt_R"), ("option", "Alt_L"),
    ("lwin", "Super_L"), ("rwin", "Super_R"), ("cmd", "Super_L"), ("command", "Super_L"), ("apps", "Menu"),
    ("capslock", "Caps_Lock"), ("numlock", "Num_Lock"), ("scrolllock", "Scroll_Lock"),
    ("up", "Up"), ("down", "Down"), ("left", "Left"), ("right", "Right"),
    ("home", "Home"), ("end", "End"),
    ("pageup", "Prior"), ("pgup", "Prior"), ("pagedown", "Next"), ("pgdn", "Next"),
    ("insert", "Insert"), ("ins", "Insert"), ("delete", "Delete"), ("del", "Delete"),
    ("pause", "Pause"), ("printscreen", "Print"), ("sysrq", "Print"),
    ("num0", "KP_0"), ("num1", "KP_1"), ("num2", "KP_2"), ("num3", "KP_3"), ("num4", "KP_4"),
    ("num5", "KP_5"), ("num6", "KP_6"), ("num7", "KP_7"), ("num8", "KP_8"), ("num9", "KP_9"),
    ("nummul", "KP_Multiply"), ("numadd", "KP_Add"), ("numsub", "KP_Subtract"),
    ("numdec", "KP_Decimal"), ("numdiv", "KP_Divide"), ("numenter", "KP_Enter"),
];

/// xkb keysym name for `key`. Keys without a table name (`vk:`/`dik:` codes we have no name
/// for) cannot be sent on Linux: code `unsupported`.
pub fn keysym(key: Key) -> Result<&'static str> {
    let name = key.name().ok_or_else(|| {
        coded(Code::Unsupported, format!("key {key} has no name; on Linux only named keys can be sent (see the key table)"))
    })?;
    KEYSYMS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, s)| *s)
        .ok_or_else(|| coded(Code::Unsupported, format!("key {name} has no X keysym mapping on Linux")))
}

/// `wtype -M/-m` modifier for modifier keys.
pub fn wtype_modifier(key: Key) -> Option<&'static str> {
    match key.name()? {
        "shift" | "lshift" | "rshift" => Some("shift"),
        "ctrl" | "lctrl" | "rctrl" => Some("ctrl"),
        "alt" | "lalt" => Some("alt"),
        "ralt" => Some("altgr"),
        "lwin" | "rwin" => Some("logo"),
        _ => None,
    }
}

fn push(args: &mut Vec<String>, a: &str, b: &str) {
    args.push(a.to_string());
    args.push(b.to_string());
}

/// `wtype` arguments that press `key` (and leave it down).
pub fn down_args(key: Key) -> Result<Vec<String>> {
    let sym = keysym(key)?;
    let mut v = Vec::new();
    if let Some(m) = wtype_modifier(key) {
        push(&mut v, "-M", m);
    }
    push(&mut v, "-P", sym);
    Ok(v)
}

/// `wtype` arguments that release `key`.
pub fn up_args(key: Key) -> Result<Vec<String>> {
    let sym = keysym(key)?;
    let mut v = Vec::new();
    push(&mut v, "-p", sym);
    if let Some(m) = wtype_modifier(key) {
        push(&mut v, "-m", m);
    }
    Ok(v)
}

/// Press, hold `hold_ms`, release.
pub fn tap_args(key: Key, hold_ms: u32) -> Result<Vec<String>> {
    let mut v = down_args(key)?;
    if hold_ms > 0 {
        push(&mut v, "-s", &hold_ms.to_string());
    }
    v.extend(up_args(key)?);
    Ok(v)
}

/// One `wtype` run for a combo: every key but the last pressed in order, the last tapped, the
/// others released in reverse order.
pub fn combo_args(keys: &[Key], hold_ms: u32) -> Result<Vec<String>> {
    let (last, mods) = keys.split_last().ok_or_else(|| anyhow::anyhow!("empty key combo"))?;
    let mut v = Vec::new();
    for m in mods {
        v.extend(down_args(*m)?);
    }
    v.extend(tap_args(*last, hold_ms)?);
    for m in mods.iter().rev() {
        v.extend(up_args(*m)?);
    }
    Ok(v)
}

/// A piece of `type_text`: a text run (one `wtype -- <text>`) or a named key (Enter, Tab).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    Text(String),
    Key(&'static str),
}

/// Split text into runs and Return/Tab keys, in logical order (`\r` is dropped so `\r\n` is
/// one Return). Nothing is reordered: bidi is the display's job.
pub fn text_segments(text: &str) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut run = String::new();
    for c in text.chars() {
        let key = match c {
            '\r' => continue,
            '\n' => "Return",
            '\t' => "Tab",
            _ => {
                run.push(c);
                continue;
            }
        };
        if !run.is_empty() {
            out.push(Segment::Text(std::mem::take(&mut run)));
        }
        out.push(Segment::Key(key));
    }
    if !run.is_empty() {
        out.push(Segment::Text(run));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(name: &str) -> Key {
        Key::by_name(name).unwrap()
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn every_key_name_has_a_keysym() {
        for (name, vk, dik) in winseat_proto::KEY_TABLE {
            let sym = keysym(Key { vk: *vk, dik: *dik }).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(!sym.is_empty());
            assert!(KEYSYMS.iter().any(|(n, _)| n == name), "{name} missing in KEYSYMS");
        }
    }

    #[test]
    fn keysym_names() {
        assert_eq!(keysym(k("enter")).unwrap(), "Return");
        assert_eq!(keysym(k("return")).unwrap(), "Return");
        assert_eq!(keysym(k("esc")).unwrap(), "Escape");
        assert_eq!(keysym(k("backspace")).unwrap(), "BackSpace");
        assert_eq!(keysym(k("pageup")).unwrap(), "Prior");
        assert_eq!(keysym(k("pgdn")).unwrap(), "Next");
        assert_eq!(keysym(k("lbracket")).unwrap(), "bracketleft");
        assert_eq!(keysym(k("num7")).unwrap(), "KP_7");
        assert_eq!(keysym(k("numenter")).unwrap(), "KP_Enter");
        assert_eq!(keysym(k("f12")).unwrap(), "F12");
        assert_eq!(keysym(k("ctrl")).unwrap(), "Control_L");
        assert_eq!(keysym(k("rshift")).unwrap(), "Shift_R");
        assert_eq!(keysym(k("lwin")).unwrap(), "Super_L");
        assert_eq!(keysym(Key::parse("vk:0x41").unwrap()).unwrap(), "a");
        let e = keysym(Key::parse("vk:0xE9").unwrap()).unwrap_err();
        assert_eq!(crate::error::code_of(&e), Code::Unsupported);
    }

    #[test]
    fn wtype_args() {
        assert_eq!(tap_args(k("a"), 120).unwrap(), strs(&["-P", "a", "-s", "120", "-p", "a"]));
        assert_eq!(tap_args(k("enter"), 0).unwrap(), strs(&["-P", "Return", "-p", "Return"]));
        assert_eq!(down_args(k("shift")).unwrap(), strs(&["-M", "shift", "-P", "Shift_L"]));
        assert_eq!(up_args(k("shift")).unwrap(), strs(&["-p", "Shift_L", "-m", "shift"]));
        let c = combo_args(&[k("ctrl"), k("shift"), k("s")], 50).unwrap();
        assert_eq!(
            c,
            strs(&[
                "-M", "ctrl", "-P", "Control_L", "-M", "shift", "-P", "Shift_L", "-P", "s", "-s", "50", "-p", "s",
                "-p", "Shift_L", "-m", "shift", "-p", "Control_L", "-m", "ctrl",
            ])
        );
        assert_eq!(combo_args(&[k("f5")], 10).unwrap(), tap_args(k("f5"), 10).unwrap());
        assert!(combo_args(&[], 10).is_err());
        assert!(combo_args(&[k("ctrl"), Key::parse("vk:0xE9").unwrap()], 10).is_err());
        assert_eq!(wtype_modifier(k("ralt")), Some("altgr"));
        assert_eq!(wtype_modifier(k("a")), None);
    }

    #[test]
    fn segments_keep_logical_order() {
        assert_eq!(
            text_segments("abc 123 שלום\r\nПривет\tx"),
            vec![
                Segment::Text("abc 123 שלום".into()),
                Segment::Key("Return"),
                Segment::Text("Привет".into()),
                Segment::Key("Tab"),
                Segment::Text("x".into()),
            ]
        );
        assert_eq!(text_segments("\n\n"), vec![Segment::Key("Return"), Segment::Key("Return")]);
        assert!(text_segments("").is_empty());
        assert!(text_segments("\r").is_empty());
    }
}
