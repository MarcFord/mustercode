//! Draws a terminal frame sent by the daemon, and turns keys into bytes.

use gpui_kit::*;
use proto::{Color, Frame};

const FONT_SIZE: f32 = 14.;
const LINE_HEIGHT: f32 = 20.;

fn cell_font() -> Font {
    font("JetBrainsMono Nerd Font")
}

pub fn cell_size(window: &Window) -> Size<Pixels> {
    let text = window.text_system();
    let id = text.resolve_font(&cell_font());
    let width = text.ch_advance(id, px(FONT_SIZE)).unwrap_or(px(8.4));
    size(width, px(LINE_HEIGHT))
}

/// Calls `on_size` with the columns and rows that fit, whenever drawn.
pub fn terminal(
    frame: Option<Frame>,
    foreground: Hsla,
    background: Hsla,
    focused: bool,
    on_size: impl Fn(u16, u16, &mut App) + 'static,
) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            let cell = cell_size(window);
            let cols = (bounds.size.width / cell.width).floor() as u16;
            let rows = (bounds.size.height / cell.height).floor() as u16;
            on_size(cols, rows, cx);
            cell
        },
        move |bounds, cell, window, cx| {
            let Some(frame) = frame else { return };
            let at = |col: u16, row: usize| {
                bounds.origin + point(cell.width * col as f32, cell.height * row as f32)
            };
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                for (row, line) in frame.lines.iter().enumerate() {
                    for run in line {
                        let mut fg = resolve(run.fg, foreground);
                        let mut bg = match run.bg {
                            Color::Default => None,
                            other => Some(resolve(other, background)),
                        };
                        if run.flags & proto::INVERSE != 0 {
                            (fg, bg) = (bg.unwrap_or(background), Some(fg));
                        }
                        if run.flags & proto::DIM != 0 {
                            fg.a *= 0.6;
                        }
                        let count = run.text.chars().count() * if run.wide { 2 } else { 1 };
                        if let Some(bg) = bg {
                            let area = size(cell.width * count as f32, cell.height);
                            window.paint_quad(fill(Bounds::new(at(run.col, row), area), bg));
                        }
                        let mut font = cell_font();
                        if run.flags & proto::BOLD != 0 {
                            font = font.bold();
                        }
                        if run.flags & proto::ITALIC != 0 {
                            font = font.italic();
                        }
                        let style = TextRun {
                            len: run.text.len(),
                            font,
                            color: fg,
                            background_color: None,
                            underline: (run.flags & proto::UNDERLINE != 0).then(|| {
                                UnderlineStyle {
                                    thickness: px(1.),
                                    color: Some(fg),
                                    wavy: false,
                                }
                            }),
                            strikethrough: None,
                        };
                        let force = (!run.wide).then_some(cell.width);
                        let shaped = window.text_system().shape_line(
                            run.text.clone().into(),
                            px(FONT_SIZE),
                            &[style],
                            force,
                        );
                        let origin = at(run.col, row);
                        let _ =
                            shaped.paint(origin, cell.height, TextAlign::Left, None, window, cx);
                    }
                }
                if let Some((col, row)) = frame.cursor {
                    let area = Bounds::new(at(col, row.into()), cell);
                    if focused {
                        window.paint_quad(fill(area, foreground.opacity(0.45)));
                    } else {
                        window.paint_quad(outline(area, foreground, BorderStyle::Solid));
                    }
                }
            });
        },
    )
    .size_full()
}

fn resolve(color: Color, default: Hsla) -> Hsla {
    // Tokyo Night.
    const BASE: [u32; 16] = [
        0x15161e, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xa9b1d6, 0x414868,
        0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xc0caf5,
    ];
    let hex = match color {
        Color::Default => return default,
        Color::Rgb(r, g, b) => u32::from_be_bytes([0, r, g, b]),
        Color::Index(i @ 0..16) => BASE[i as usize],
        Color::Index(i @ 16..232) => {
            let level = |n: u32| if n == 0 { 0 } else { 55 + n * 40 };
            let i = i as u32 - 16;
            level(i / 36) << 16 | level(i / 6 % 6) << 8 | level(i % 6)
        }
        Color::Index(i) => (8 + (i as u32 - 232) * 10) * 0x010101,
    };
    rgb(hex).into()
}

/// The bytes a terminal program expects for a key press.
pub fn key_bytes(key: &Keystroke, app_cursor: bool) -> Option<String> {
    let m = &key.modifiers;
    if m.platform {
        return None;
    }
    // xterm's modifier parameter.
    let code = 1 + m.shift as u8 + 2 * m.alt as u8 + 4 * m.control as u8;
    let arrow = |c: char| match (code, app_cursor) {
        (1, true) => format!("\x1bO{c}"),
        (1, false) => format!("\x1b[{c}"),
        _ => format!("\x1b[1;{code}{c}"),
    };
    let tilde = |n: u8| {
        if code == 1 {
            format!("\x1b[{n}~")
        } else {
            format!("\x1b[{n};{code}~")
        }
    };
    let bytes = match key.key.as_str() {
        "enter" if m.shift || m.alt => "\x1b\r".into(),
        "enter" => "\r".into(),
        "tab" if m.shift => "\x1b[Z".into(),
        "tab" => "\t".into(),
        "escape" => "\x1b".into(),
        "backspace" if m.alt => "\x1b\x7f".into(),
        "backspace" => "\x7f".into(),
        "up" => arrow('A'),
        "down" => arrow('B'),
        "right" => arrow('C'),
        "left" => arrow('D'),
        "home" => arrow('H'),
        "end" => arrow('F'),
        "insert" => tilde(2),
        "delete" => tilde(3),
        "pageup" => tilde(5),
        "pagedown" => tilde(6),
        "space" if m.control => "\0".into(),
        k if m.control && k.len() == 1 => {
            let c = k.as_bytes()[0].to_ascii_uppercase();
            if !(b'@'..=b'_').contains(&c) {
                return None;
            }
            let control = ((c & 0x1f) as char).to_string();
            if m.alt {
                format!("\x1b{control}")
            } else {
                control
            }
        }
        k if m.alt && k.chars().count() == 1 => {
            format!("\x1b{}", key.key_char.as_deref().unwrap_or(k))
        }
        _ => key.key_char.clone()?,
    };
    Some(bytes)
}
