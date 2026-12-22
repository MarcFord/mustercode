//! What terminal programs expect for each key.

use gpui_kit::Keystroke;

/// The bytes for a key, or `None` when it is text. Text comes through the
/// system's input method instead, so that composed characters work.
pub fn bytes(key: &Keystroke, app_cursor: bool) -> Option<String> {
    let m = &key.modifiers;
    if m.platform {
        return None;
    }
    let text = key.key_char.as_deref().filter(|text| !text.chars().any(char::is_control));
    // AltGr arrives as Ctrl+Alt on Windows, and Option writes characters on macOS.
    if text.is_some() && m.alt && (m.control || cfg!(target_os = "macos")) {
        return None;
    }
    // xterm's way of saying which modifiers are held.
    let code = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.control);
    let letter = |letter: char| match (code, app_cursor) {
        (1, true) => format!("\x1bO{letter}"),
        (1, false) => format!("\x1b[{letter}"),
        _ => format!("\x1b[1;{code}{letter}"),
    };
    let number = |number: u8| match code {
        1 => format!("\x1b[{number}~"),
        _ => format!("\x1b[{number};{code}~"),
    };
    let function = |letter: char| match code {
        1 => format!("\x1bO{letter}"),
        _ => format!("\x1b[1;{code}{letter}"),
    };
    let escape = if m.alt { "\x1b" } else { "" };
    Some(match key.key.as_str() {
        // Agents read this as a new line in the prompt.
        "enter" if m.shift || m.alt => "\x1b\r".into(),
        "enter" => "\r".into(),
        "tab" if m.shift => "\x1b[Z".into(),
        "tab" => format!("{escape}\t"),
        "escape" => format!("{escape}\x1b"),
        "backspace" if m.control => format!("{escape}\x08"),
        "backspace" => format!("{escape}\x7f"),
        "up" => letter('A'),
        "down" => letter('B'),
        "right" => letter('C'),
        "left" => letter('D'),
        "home" => letter('H'),
        "end" => letter('F'),
        "insert" => number(2),
        "delete" => number(3),
        "pageup" => number(5),
        "pagedown" => number(6),
        "f1" => function('P'),
        "f2" => function('Q'),
        "f3" => function('R'),
        "f4" => function('S'),
        "f5" => number(15),
        "f6" => number(17),
        "f7" => number(18),
        "f8" => number(19),
        "f9" => number(20),
        "f10" => number(21),
        "f11" => number(23),
        "f12" => number(24),
        "space" if m.control => format!("{escape}\0"),
        name if m.control && name.len() == 1 => {
            let letter = name.as_bytes()[0].to_ascii_uppercase();
            let letter = if letter == b'/' { b'_' } else { letter };
            if !(b'@'..=b'_').contains(&letter) {
                return None;
            }
            format!("{escape}{}", char::from(letter & 0x1f))
        }
        name if m.alt && name.chars().count() == 1 => format!("\x1b{}", text.unwrap_or(name)),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_become_what_terminals_expect() {
        let send = |keys: &'static str| bytes(&Keystroke::parse(keys).unwrap(), false);
        for (keys, expected) in [
            ("enter", "\r"),
            ("shift-enter", "\x1b\r"),
            ("ctrl-c", "\x03"),
            ("ctrl-[", "\x1b"),
            ("ctrl-/", "\x1f"),
            ("ctrl-space", "\0"),
            ("up", "\x1b[A"),
            ("ctrl-right", "\x1b[1;5C"),
            ("shift-tab", "\x1b[Z"),
            ("alt-backspace", "\x1b\x7f"),
            ("delete", "\x1b[3~"),
            ("f5", "\x1b[15~"),
            ("f1", "\x1bOP"),
        ] {
            assert_eq!(send(keys).as_deref(), Some(expected), "{keys}");
        }
        assert_eq!(send("a"), None);
        assert_eq!(bytes(&Keystroke::parse("up").unwrap(), true).as_deref(), Some("\x1bOA"));
        let alt_gr =
            Keystroke { key_char: Some("@".into()), ..Keystroke::parse("ctrl-alt-q").unwrap() };
        assert_eq!(bytes(&alt_gr, false), None);
    }
}
