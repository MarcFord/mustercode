//! Turns key presses into what terminal programs expect to read.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Leaves the session. Terminals report Ctrl+] as Ctrl+5.
pub fn is_detach(key: &KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char(']' | '5' | '\u{1d}'))
}

pub fn encode(key: &KeyEvent, app_cursor: bool) -> Option<String> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);

    let letter = |letter: char| match (modifier, app_cursor) {
        (1, true) => format!("\x1bO{letter}"),
        (1, false) => format!("\x1b[{letter}"),
        _ => format!("\x1b[1;{modifier}{letter}"),
    };
    let number = |number: u8| match modifier {
        1 => format!("\x1b[{number}~"),
        _ => format!("\x1b[{number};{modifier}~"),
    };
    let plain = |text: String| if alt { format!("\x1b{text}") } else { text };

    Some(match key.code {
        KeyCode::Char(c) if ctrl => plain(control(c)?.to_string()),
        KeyCode::Char(c) => plain(c.to_string()),
        // Agents read this as a new line instead of sending the prompt.
        KeyCode::Enter if shift || alt => "\x1b\r".into(),
        KeyCode::Enter => "\r".into(),
        KeyCode::Tab => plain("\t".into()),
        KeyCode::BackTab => "\x1b[Z".into(),
        KeyCode::Backspace if ctrl => "\x08".into(),
        KeyCode::Backspace => plain("\x7f".into()),
        KeyCode::Esc => plain("\x1b".into()),
        KeyCode::Up => letter('A'),
        KeyCode::Down => letter('B'),
        KeyCode::Right => letter('C'),
        KeyCode::Left => letter('D'),
        KeyCode::Home => letter('H'),
        KeyCode::End => letter('F'),
        KeyCode::Insert => number(2),
        KeyCode::Delete => number(3),
        KeyCode::PageUp => number(5),
        KeyCode::PageDown => number(6),
        KeyCode::F(n @ 1..=4) => {
            let last = char::from(b'P' + n - 1);
            if modifier == 1 {
                format!("\x1bO{last}")
            } else {
                format!("\x1b[1;{modifier}{last}")
            }
        }
        KeyCode::F(n @ 5..=12) => number([15, 17, 18, 19, 20, 21, 23, 24][usize::from(n) - 5]),
        _ => return None,
    })
}

fn control(c: char) -> Option<char> {
    Some(match c.to_ascii_lowercase() {
        c @ 'a'..='z' => char::from(c as u8 - b'a' + 1),
        ' ' | '@' | '2' => '\0',
        '[' | '3' => '\x1b',
        '\\' | '4' => '\x1c',
        ']' | '5' => '\x1d',
        '^' | '6' => '\x1e',
        '_' | '/' | '7' => '\x1f',
        '?' | '8' => '\x7f',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        let (none, ctrl, alt) = (KeyModifiers::NONE, KeyModifiers::CONTROL, KeyModifiers::ALT);
        for (code, modifiers, app_cursor, expected) in [
            (KeyCode::Char('é'), none, false, "é"),
            (KeyCode::Char('c'), ctrl, false, "\x03"),
            (KeyCode::Char('b'), alt, false, "\x1bb"),
            (KeyCode::Up, none, false, "\x1b[A"),
            (KeyCode::Up, none, true, "\x1bOA"),
            (KeyCode::Left, ctrl, true, "\x1b[1;5D"),
            (KeyCode::Delete, none, false, "\x1b[3~"),
            (KeyCode::F(5), none, false, "\x1b[15~"),
            (KeyCode::F(12), KeyModifiers::SHIFT, false, "\x1b[24;2~"),
        ] {
            let key = KeyEvent::new(code, modifiers);
            assert_eq!(
                encode(&key, app_cursor).as_deref(),
                Some(expected),
                "{key:?}"
            );
        }
        assert!(is_detach(&KeyEvent::new(KeyCode::Char('5'), ctrl)));
    }
}
