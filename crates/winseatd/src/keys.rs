//! Key combos (`"ctrl+s"`) and text → pipe commands (`key_down`/`key_up`/`tap`/`char`).
//!
//! `type_text` sends what a US keyboard layout produces with key presses (ASCII letters,
//! digits, punctuation, space, Enter, Tab) as key taps, so games that read key state still see
//! them. Every other character (Hebrew, Russian, emoji, ...) goes as `char U+XXXX` (WM_CHAR).
//! Text is sent strictly in logical (stored) order; nothing is reversed or reordered — bidi is
//! the display's job.

use anyhow::{Result, bail};
use winseat_proto::Key;

/// `"i"`, `"ctrl+s"`, `"shift+f1"`, `"ctrl+alt+del"`: modifiers first, the last part is tapped.
pub fn parse_combo(s: &str) -> Result<Vec<Key>> {
    let s = s.trim();
    if s.is_empty() {
        bail!("empty key");
    }
    let mut keys = Vec::new();
    for part in s.split('+') {
        let part = part.trim();
        if part.is_empty() {
            bail!("bad key combo {s:?} (use names like ctrl+s; '+' itself is 'numadd' or 'shift+equals')");
        }
        keys.push(Key::parse(part).map_err(|e| anyhow::anyhow!("{e}"))?);
    }
    Ok(keys)
}

/// One typed character: `key`, with Shift held when `shift`. (On Linux the text goes to wtype
/// as is; strokes are only counted there.)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct Stroke {
    pub shift: bool,
    pub key: Key,
}

fn named(name: &str) -> Key {
    Key::by_name(name).expect("name is in winseat_proto::KEY_TABLE")
}

/// Key name and Shift state for one character on a US layout, or None.
fn char_key(c: char) -> Option<(bool, &'static str)> {
    const SHIFTED: &[(char, &str)] = &[
        ('!', "1"), ('@', "2"), ('#', "3"), ('$', "4"), ('%', "5"), ('^', "6"), ('&', "7"),
        ('*', "8"), ('(', "9"), (')', "0"), ('_', "minus"), ('+', "equals"), ('{', "lbracket"),
        ('}', "rbracket"), (':', "semicolon"), ('"', "apostrophe"), ('~', "grave"),
        ('|', "backslash"), ('<', "comma"), ('>', "period"), ('?', "slash"),
    ];
    const PLAIN: &[(char, &str)] = &[
        (' ', "space"), ('\n', "enter"), ('\t', "tab"), ('-', "minus"), ('=', "equals"),
        ('[', "lbracket"), (']', "rbracket"), (';', "semicolon"), ('\'', "apostrophe"),
        ('`', "grave"), ('\\', "backslash"), (',', "comma"), ('.', "period"), ('/', "slash"),
    ];
    const LETTERS: &str = "abcdefghijklmnopqrstuvwxyz";
    const DIGITS: &str = "0123456789";
    if c.is_ascii_lowercase() {
        let i = c as usize - 'a' as usize;
        return Some((false, &LETTERS[i..i + 1]));
    }
    if c.is_ascii_uppercase() {
        let i = c as usize - 'A' as usize;
        return Some((true, &LETTERS[i..i + 1]));
    }
    if c.is_ascii_digit() {
        let i = c as usize - '0' as usize;
        return Some((false, &DIGITS[i..i + 1]));
    }
    if let Some((_, n)) = PLAIN.iter().find(|(ch, _)| *ch == c) {
        return Some((false, *n));
    }
    SHIFTED.iter().find(|(ch, _)| *ch == c).map(|(_, n)| (true, *n))
}

/// One unit of typed text: a key stroke, or a character sent as WM_CHAR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum TextItem {
    Stroke(Stroke),
    Char(char),
}

/// Items for `text`, in logical order (`\r` is ignored so `\r\n` is one Enter). Characters a US
/// layout types with keys become strokes, everything else `Char`. Fails only on U+0000, which
/// the pipe cannot carry.
pub fn text_to_items(text: &str) -> Result<Vec<TextItem>> {
    let mut out = Vec::new();
    for (i, c) in text.chars().enumerate() {
        match c {
            '\r' => continue,
            '\0' => bail!("type_text: U+0000 at position {i} cannot be typed"),
            _ => {}
        }
        out.push(match char_key(c) {
            Some((shift, name)) => TextItem::Stroke(Stroke { shift, key: named(name) }),
            None => TextItem::Char(c),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos() {
        let k = parse_combo("ctrl+S").unwrap();
        assert_eq!(k, vec![named("ctrl"), named("s")]);
        assert_eq!(parse_combo(" i ").unwrap(), vec![named("i")]);
        assert!(parse_combo("ctrl+").is_err());
        assert!(parse_combo("").is_err());
        assert!(parse_combo("ctrl+nokey").is_err());
    }

    fn st(shift: bool, name: &str) -> TextItem {
        TextItem::Stroke(Stroke { shift, key: named(name) })
    }

    #[test]
    fn text_ascii() {
        let s = text_to_items("Hi!\r\n\t").unwrap();
        assert_eq!(s, vec![st(true, "h"), st(false, "i"), st(true, "1"), st(false, "enter"), st(false, "tab")]);
    }

    #[test]
    fn text_unicode_keeps_logical_order() {
        // Mixed Hebrew + English + digits: exactly the stored order, never reversed.
        let s = text_to_items("ab 12 שלום!").unwrap();
        assert_eq!(
            s,
            vec![
                st(false, "a"),
                st(false, "b"),
                st(false, "space"),
                st(false, "1"),
                st(false, "2"),
                st(false, "space"),
                TextItem::Char('ש'),
                TextItem::Char('ל'),
                TextItem::Char('ו'),
                TextItem::Char('ם'),
                st(true, "1"),
            ]
        );
        let s = text_to_items("Привет").unwrap();
        assert_eq!(s.len(), 6);
        assert!(s.iter().all(|i| matches!(i, TextItem::Char(_))));
        assert_eq!(s[0], TextItem::Char('П'));
        // Emoji outside the BMP is one item (the hook splits it into a surrogate pair).
        assert_eq!(text_to_items("😀").unwrap(), vec![TextItem::Char('\u{1F600}')]);
        // Non-ASCII Latin and control characters without a US key go as WM_CHAR too.
        assert_eq!(text_to_items("é\u{8}").unwrap(), vec![TextItem::Char('é'), TextItem::Char('\u{8}')]);
        assert!(text_to_items("a\0").is_err());
        assert!(text_to_items("").unwrap().is_empty());
    }
}
