//! Turns terminal cells into runs of text that share a style.

use alacritty_terminal::{
    term::cell::{Cell, Flags},
    vte::ansi::{self, NamedColor},
};
use mustercode_protocol::{Color, Line, Run, Style};

/// Cells that only mark where a wide character continues.
const SPACERS: Flags = Flags::WIDE_CHAR_SPACER.union(Flags::LEADING_WIDE_CHAR_SPACER);
/// These show even where there is no text.
const DRAWN: Flags = Flags::ALL_UNDERLINES.union(Flags::STRIKEOUT).union(Flags::INVERSE);

pub fn line(cells: &[Cell], scratch: &mut String) -> Line {
    let mut line = Line::new();
    each(cells, scratch, |col, width, style, text| {
        line.push(Run { col, width, text: text.to_owned(), style });
    });
    line
}

/// Adds the text of a row, without blanks at its end.
pub fn text(cells: &[Cell], out: &mut String) {
    let start = out.len();
    for cell in &cells[..used(cells)] {
        if !cell.flags.intersects(SPACERS) {
            push(cell, out);
        }
    }
    out.truncate(start + out[start..].trim_end().len());
}

/// Calls `emit` with the column, width, style and text of each run.
///
/// Every row that scrolls away passes through here, so it has to be fast.
pub fn each(cells: &[Cell], text: &mut String, mut emit: impl FnMut(u16, u16, Style, &str)) {
    let cells = &cells[..used(cells)];
    let mut start = 0;
    while let Some(first) = cells.get(start) {
        if first.flags.intersects(SPACERS) || blank(first) {
            start += 1;
            continue;
        }
        text.clear();
        push(first, text);
        let mut end = start + 1;
        let mut width = 1;
        if first.flags.contains(Flags::WIDE_CHAR) {
            width = 2;
        } else if first.zerowidth().is_none() {
            let same = |cell: &&Cell| same_style(first, cell) && cell.extra.is_none();
            for cell in cells[end..].iter().take_while(same) {
                push(cell, text);
                end += 1;
            }
            width = end - start;
            if !draws_blanks(first) {
                let shown = text.trim_end_matches(' ').len();
                width -= text.len() - shown;
                text.truncate(shown);
            }
        }
        emit(start as u16, width as u16, style(first), text);
        start = end;
    }
}

/// Up to the last cell that shows something. Most rows are mostly blank, so
/// this looks at several cells at once.
fn used(cells: &[Cell]) -> usize {
    let mut end = cells.len();
    while end >= 8 && cells[end - 8..end].iter().fold(true, |all, cell| all & plain_blank(cell)) {
        end -= 8;
    }
    cells[..end].iter().rposition(|cell| !blank(cell)).map_or(0, |last| last + 1)
}

/// Nearly every blank cell is like this.
#[inline]
fn plain_blank(cell: &Cell) -> bool {
    (cell.c == ' ')
        & cell.flags.is_empty()
        & cell.extra.is_none()
        & (cell.bg == ansi::Color::Named(NamedColor::Background))
}

fn blank(cell: &Cell) -> bool {
    plain_blank(cell)
        || ((cell.c == ' ' || cell.c.is_control() || cell.flags.contains(Flags::HIDDEN))
            && !draws_blanks(cell)
            && cell.zerowidth().is_none())
}

fn draws_blanks(cell: &Cell) -> bool {
    cell.flags.intersects(DRAWN) || color(cell.bg) != Color::Default
}

fn same_style(a: &Cell, b: &Cell) -> bool {
    a.fg == b.fg && a.bg == b.bg && (a.flags ^ b.flags).difference(Flags::WRAPLINE).is_empty()
}

#[inline]
fn push(cell: &Cell, text: &mut String) {
    if cell.flags.contains(Flags::HIDDEN) || cell.c.is_control() {
        text.push(' ');
        return;
    }
    text.push(cell.c);
    text.extend(cell.zerowidth().into_iter().flatten());
}

fn style(cell: &Cell) -> Style {
    Style {
        fg: color(cell.fg),
        bg: color(cell.bg),
        bold: cell.flags.contains(Flags::BOLD),
        dim: cell.flags.contains(Flags::DIM),
        italic: cell.flags.contains(Flags::ITALIC),
        underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
        strikeout: cell.flags.contains(Flags::STRIKEOUT),
        inverse: cell.flags.contains(Flags::INVERSE),
    }
}

fn color(color: ansi::Color) -> Color {
    match color {
        ansi::Color::Spec(rgb) => Color::Rgb(rgb.r, rgb.g, rgb.b),
        ansi::Color::Indexed(index) => Color::Index(index),
        ansi::Color::Named(name) => match name {
            NamedColor::DimBlack => Color::Index(0),
            NamedColor::DimRed => Color::Index(1),
            NamedColor::DimGreen => Color::Index(2),
            NamedColor::DimYellow => Color::Index(3),
            NamedColor::DimBlue => Color::Index(4),
            NamedColor::DimMagenta => Color::Index(5),
            NamedColor::DimCyan => Color::Index(6),
            NamedColor::DimWhite => Color::Index(7),
            _ => u8::try_from(name as usize)
                .ok()
                .filter(|index| *index < 16)
                .map_or(Color::Default, Color::Index),
        },
    }
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::{
        event::VoidListener,
        grid::Dimensions,
        index::{Column, Line as GridLine},
        term::{Config, Term, test::TermSize},
        vte::ansi::Processor,
    };

    use super::*;
    use crate::history::History;

    fn row<T>(bytes: &[u8], read: impl FnOnce(&[Cell]) -> T) -> T {
        let mut term = Term::new(Config::default(), &TermSize::new(20, 2), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, bytes);
        assert_eq!(term.columns(), 20);
        read(&term.grid()[GridLine(0)][Column(0)..])
    }

    fn shown(bytes: &[u8]) -> Vec<(u16, u16, String)> {
        let line = row(bytes, |cells| line(cells, &mut String::new()));
        line.into_iter().map(|run| (run.col, run.width, run.text)).collect()
    }

    #[test]
    fn groups_cells_by_style() {
        let expected = [(0, 2, "ab".into()), (2, 5, "cd ef".into()), (9, 1, "g".into())];
        assert_eq!(shown(b"ab\x1b[31mcd ef\x1b[0m  g"), expected);
    }

    #[test]
    fn wide_and_combined_characters_stand_alone() {
        let expected = [(0, 1, "a"), (1, 2, "日"), (3, 1, "b"), (5, 1, "e\u{301}"), (6, 1, "f")];
        let expected = expected.map(|(col, width, text)| (col, width, text.to_owned()));
        assert_eq!(shown("a日b e\u{301}f".as_bytes()), expected);
    }

    #[test]
    fn coloured_blanks_are_kept() {
        assert_eq!(shown(b"\x1b[41m  \x1b[0m"), [(0, 2, "  ".into())]);
        assert_eq!(
            shown(b"\x1b[41mab\x1b[0m \x1b[41mc"),
            [(0, 2, "ab".into()), (3, 1, "c".into())]
        );
        assert_eq!(shown(b"\x1b[31m  \x1b[0m"), []);
    }

    #[test]
    fn history_shows_what_the_screen_showed() {
        for bytes in ["plain text", "\x1b[1;4;38;2;9;8;7mA b\x1b[0m 日 e\u{301}", "", "\x1b[7m  "]
        {
            let mut history = History::new(20);
            let screen = row(bytes.as_bytes(), |cells| {
                history.push(cells, &mut String::new());
                line(cells, &mut String::new())
            });
            assert_eq!(history.view(1, 1), [screen], "{bytes:?}");
        }
    }
}
