//! Draws a terminal's screen, and works out what a selection covers.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{component::ActiveTheme as _, *};
use mustercode_protocol::{Color, Run, Screen};

use crate::{settings::TerminalFont, theme::Palette};

/// Where the screen was last drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Grid {
    pub origin: Point<Pixels>,
    pub cell: Size<Pixels>,
    pub cols: u16,
    pub rows: u16,
}

impl Grid {
    fn new(bounds: Bounds<Pixels>, window: &Window, cx: &App) -> Self {
        let TerminalFont { family, size: font_size } = cx.global::<TerminalFont>();
        let text = window.text_system();
        let font_size = px(*font_size);
        let id = text.resolve_font(&font(family.clone()));
        let width = text.ch_advance(id, font_size).unwrap_or(font_size * 0.6);
        // Lines touch, so that boxes drawn with characters have no gaps.
        let height = (text.ascent(id, font_size) + text.descent(id, font_size).abs()).ceil();
        let count = |space: Pixels, one: Pixels| (space / one).floor().clamp(1., 1000.) as u16;
        Self {
            origin: bounds.origin,
            cell: size(width, height),
            cols: count(bounds.size.width, width),
            rows: count(bounds.size.height, height),
        }
    }

    fn at(&self, col: u16, row: usize) -> Point<Pixels> {
        self.origin + point(self.cell.width * f32::from(col), self.cell.height * row as f32)
    }

    pub fn cell_bounds(&self, col: u16, row: u16) -> Bounds<Pixels> {
        Bounds::new(self.at(col, row.into()), self.cell)
    }

    /// The cell at a place in the window, or the nearest one.
    pub fn cell_at(&self, position: Point<Pixels>) -> (u16, usize) {
        let place = position - self.origin;
        let index = |offset: Pixels, one: Pixels, count: u16| {
            if one == px(0.) {
                return 0;
            }
            (offset / one).floor().clamp(0., f32::from(count.saturating_sub(1))) as u16
        };
        let col = index(place.x, self.cell.width, self.cols);
        (col, index(place.y, self.cell.height, self.rows).into())
    }
}

/// Selected cells. Rows count from the oldest line, so that a selection stays
/// with its text when the terminal scrolls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Selection {
    pub start: (usize, u16),
    pub end: (usize, u16),
}

impl Selection {
    /// The selected columns of a row, the last one included.
    fn columns(&self, row: usize, cols: u16) -> Option<(u16, u16)> {
        let (start, end) = (self.start.min(self.end), self.start.max(self.end));
        if !(start.0..=end.0).contains(&row) {
            return None;
        }
        let first = if row == start.0 { start.1 } else { 0 };
        let last = if row == end.0 { end.1 } else { cols.saturating_sub(1) };
        Some((first, last))
    }

    /// The selected text that is on the screen.
    pub fn text(&self, screen: &Screen) -> String {
        let top = top(screen);
        let mut lines = Vec::new();
        for (index, line) in screen.lines.iter().enumerate() {
            let Some((first, last)) = self.columns(top + index, screen.frame.cols) else {
                continue;
            };
            let mut text = String::new();
            let mut next = first;
            for (col, width, cell) in cells(line) {
                if (first..=last).contains(&col) {
                    text.extend(std::iter::repeat_n(' ', col.saturating_sub(next).into()));
                    text.push_str(cell);
                    next = col + width;
                }
            }
            lines.push(text.trim_end().to_owned());
        }
        lines.join("\n")
    }

    /// The word around a cell.
    pub fn word(screen: &Screen, row: usize, col: u16) -> Self {
        let line = screen.lines.get(row).map_or(&[][..], |line| line);
        let (mut first, mut last) = (col, col);
        let mut previous_end = None;
        for (start, width, cell) in cells(line) {
            let space = cell.chars().all(|c| c.is_whitespace() || "\"'`()[]{}<>|│".contains(c));
            if space {
                previous_end = None;
                continue;
            }
            // `first` is where the current word begins.
            let begin = previous_end.filter(|(_, end)| *end == start).map_or(start, |(b, _)| b);
            previous_end = Some((begin, start + width));
            if begin <= col && col < start + width {
                first = begin;
                last = last.max(start + width - 1);
            } else if begin <= col {
                last = last.max(start + width - 1);
            }
        }
        let row = top(screen) + row;
        Self { start: (row, first), end: (row, last) }
    }

    pub fn line(screen: &Screen, row: usize) -> Self {
        let row = top(screen) + row;
        Self { start: (row, 0), end: (row, screen.frame.cols.saturating_sub(1)) }
    }
}

/// The number of the first line on the screen, counted from the oldest.
pub fn top(screen: &Screen) -> usize {
    screen.frame.history - screen.frame.offset.min(screen.frame.history)
}

/// Each character of a line, with its column and width.
fn cells(line: &[Run]) -> impl Iterator<Item = (u16, u16, &str)> {
    line.iter().flat_map(|run| {
        // Wide characters and ones with marks have a run of their own.
        let simple = run.text.chars().count() == usize::from(run.width);
        let whole = (!simple).then_some((run.col, run.width, run.text.as_str()));
        let each = run.text.char_indices().zip(run.col..).filter(move |_| simple);
        let each = each.map(|((at, c), col)| (col, 1, &run.text[at..at + c.len_utf8()]));
        whole.into_iter().chain(each)
    })
}

pub struct Shown {
    pub screen: Rc<Screen>,
    pub selection: Option<Selection>,
    pub focused: bool,
    /// Text that an input method is still composing.
    pub composing: Option<SharedString>,
}

/// Draws the screen, and calls `on_layout` before with where it will be.
pub fn terminal(
    shown: Shown,
    grid: Rc<Cell<Grid>>,
    on_layout: impl Fn(Grid, &mut Window, &mut App) + 'static,
    on_paint: impl FnOnce(Bounds<Pixels>, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            let new = Grid::new(bounds, window, cx);
            grid.set(new);
            on_layout(new, window, cx);
            new
        },
        move |bounds, grid, window, cx| {
            on_paint(bounds, window, cx);
            let mask = ContentMask { bounds };
            window.with_content_mask(Some(mask), |window| paint(&shown, &grid, window, cx));
        },
    )
    .size_full()
}

fn paint(shown: &Shown, grid: &Grid, window: &mut Window, cx: &mut App) {
    let TerminalFont { family, size: font_size } = cx.global::<TerminalFont>();
    let (family, font_size) = (family.clone(), px(*font_size));
    let (foreground, background) = (cx.theme().foreground, cx.theme().background);
    let selected = cx.theme().selection;
    let screen = &shown.screen;
    let top = top(screen);
    let area = |col: u16, row: usize, width: u16| {
        let width = grid.cell.width * f32::from(width);
        Bounds::new(grid.at(col, row), size(width, grid.cell.height))
    };
    let draw =
        |text: SharedString, runs: &[TextRun], at, force, window: &mut Window, cx: &mut App| {
            let line = window.text_system().shape_line(text, font_size, runs, force);
            // This fails only for a glyph that cannot be drawn.
            let _ = line.paint(at, grid.cell.height, TextAlign::Left, None, window, cx);
        };
    for (row, line) in screen.lines.iter().enumerate() {
        for run in line {
            let style = &run.style;
            let mut fg = resolve(style.fg, foreground, style.bold, cx);
            let mut bg =
                (style.bg != Color::Default).then(|| resolve(style.bg, background, false, cx));
            if style.inverse {
                (fg, bg) = (bg.unwrap_or(background), Some(fg));
            }
            if style.dim {
                fg.a *= 0.6;
            }
            if let Some(bg) = bg {
                window.paint_quad(fill(area(run.col, row, run.width), bg));
            }
            if run.text.trim().is_empty() && !style.underline && !style.strikeout {
                continue;
            }
            let mut font = font(family.clone());
            if style.bold {
                font = font.bold();
            }
            if style.italic {
                font = font.italic();
            }
            let text_run = TextRun {
                len: run.text.len(),
                font,
                color: fg,
                background_color: None,
                underline: style.underline.then(|| UnderlineStyle {
                    thickness: px(1.),
                    color: Some(fg),
                    wavy: false,
                }),
                strikethrough: style
                    .strikeout
                    .then(|| StrikethroughStyle { thickness: px(1.), color: Some(fg) }),
            };
            let simple = run.text.chars().count() == usize::from(run.width);
            let force = simple.then_some(grid.cell.width);
            draw(run.text.clone().into(), &[text_run], grid.at(run.col, row), force, window, cx);
        }
        let columns = shown.selection.and_then(|s| s.columns(top + row, screen.frame.cols));
        if let Some((first, last)) = columns.filter(|(first, last)| first <= last) {
            window.paint_quad(fill(area(first, row, last - first + 1), selected.opacity(0.5)));
        }
    }
    let Some((col, row)) = screen.frame.cursor else { return };
    let cursor = area(col, row.into(), 1);
    if let Some(text) = &shown.composing {
        let run = TextRun {
            len: text.len(),
            font: font(family),
            color: foreground,
            background_color: None,
            underline: Some(UnderlineStyle { thickness: px(1.), ..Default::default() }),
            strikethrough: None,
        };
        let line = window.text_system().shape_line(text.clone(), font_size, &[run], None);
        let covered = size(line.width, grid.cell.height);
        window.paint_quad(fill(Bounds::new(cursor.origin, covered), background));
        let _ = line.paint(cursor.origin, grid.cell.height, TextAlign::Left, None, window, cx);
    } else if shown.focused {
        window.paint_quad(fill(cursor, cx.theme().caret.opacity(0.5)));
    } else {
        window.paint_quad(outline(cursor, cx.theme().muted_foreground, BorderStyle::Solid));
    }
}

fn resolve(color: Color, default: Hsla, bold: bool, cx: &App) -> Hsla {
    let hex = match color {
        Color::Default => return default,
        Color::Rgb(r, g, b) => u32::from_be_bytes([0, r, g, b]),
        Color::Index(index @ 0..16) => {
            let bright = if bold && index < 8 { 8 } else { 0 };
            return cx.global::<Palette>().terminal[usize::from(index + bright)];
        }
        Color::Index(index @ 16..232) => {
            let level = |n: u32| if n == 0 { 0 } else { 55 + n * 40 };
            let index = u32::from(index) - 16;
            level(index / 36) << 16 | level(index / 6 % 6) << 8 | level(index % 6)
        }
        Color::Index(index) => (8 + (u32::from(index) - 232) * 10) * 0x01_0101,
    };
    rgb(hex).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    // The window library has one of its own.
    use core::prelude::v1::test;
    use mustercode_protocol::{Frame, Line, Style};

    fn screen(lines: &[&[(u16, u16, &str)]]) -> Screen {
        let run = |(col, width, text): &(u16, u16, &str)| Run {
            col: *col,
            width: *width,
            text: (*text).into(),
            style: Style::default(),
        };
        let lines: Vec<Line> = lines.iter().map(|line| line.iter().map(run).collect()).collect();
        let mut screen = Screen::default();
        screen.update(Frame {
            cols: 20,
            rows: lines.len() as u16,
            history: 5,
            lines: (0..).zip(lines).collect(),
            ..Frame::default()
        });
        screen
    }

    #[test]
    fn selections_become_text() {
        let screen = screen(&[&[(0, 5, "hello"), (6, 2, "日"), (8, 3, "abc")], &[(2, 3, "end")]]);
        let text = |start, end| Selection { start, end }.text(&screen);
        assert_eq!(text((5, 1), (5, 8)), "ello 日a");
        assert_eq!(text((6, 3), (5, 8)), "abc\n  en");
        // Scrolled away.
        assert_eq!(text((1, 0), (2, 3)), "");
    }

    #[test]
    fn finds_words() {
        let screen = screen(&[&[(0, 9, "see (a/b)"), (9, 2, "日"), (11, 4, "x yz")]]);
        let word = |col| Selection::word(&screen, 0, col).text(&screen);
        assert_eq!(word(1), "see");
        assert_eq!(word(6), "a/b");
        assert_eq!(word(9), "日x");
        assert_eq!(word(14), "yz");
    }

    #[test]
    fn finds_the_cell_under_the_pointer() {
        let grid = Grid {
            origin: point(px(10.), px(20.)),
            cell: size(px(8.), px(16.)),
            cols: 10,
            rows: 4,
        };
        assert_eq!(grid.cell_at(point(px(27.), px(37.))), (2, 1));
        assert_eq!(grid.cell_at(point(px(0.), px(999.))), (0, 3));
    }
}
