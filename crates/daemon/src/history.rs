//! What has scrolled off a terminal's screen, kept small.
//!
//! A terminal cell takes 24 bytes, even when blank, so ten thousand rows of
//! cells take over 20 MB. Here a row is only its text and styles, and older
//! rows are compressed in blocks.

use std::collections::VecDeque;

use alacritty_terminal::term::cell::{Cell, Flags};
use mustercode_protocol::{Color, Line, Run, Style};

use crate::runs;

const MAX_ROWS: usize = 10_000;
/// Small enough to read quickly when scrolling, large enough to compress well.
const BLOCK: usize = 32 * 1024;
const WRAPPED: u32 = 1 << 31;

pub struct History {
    width: usize,
    /// Oldest first.
    blocks: VecDeque<Block>,
    /// The newest rows.
    open: Vec<u8>,
    open_rows: usize,
    rows: usize,
}

struct Block {
    bytes: Box<[u8]>,
    rows: usize,
    /// The size before compression, once compressed.
    size: Option<usize>,
}

struct Row {
    line: Line,
    /// Continues on the next row.
    wrapped: bool,
}

impl History {
    pub fn new(width: usize) -> Self {
        Self { width, blocks: VecDeque::new(), open: Vec::new(), open_rows: 0, rows: 0 }
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn clear(&mut self) {
        *self = Self::new(self.width);
    }

    pub fn push(&mut self, cells: &[Cell], scratch: &mut String) {
        let wrapped = cells.last().is_some_and(|cell| cell.flags.contains(Flags::WRAPLINE));
        self.add_row(wrapped, |out| {
            runs::each(cells, scratch, |col, width, style, text| {
                write_run(out, col, width, &style, text);
            });
        });
    }

    fn add_row(&mut self, wrapped: bool, write: impl FnOnce(&mut Vec<u8>)) {
        let start = self.open.len();
        self.open.extend_from_slice(&[0; 4]);
        write(&mut self.open);
        let size = (self.open.len() - start - 4) as u32;
        let header = size | if wrapped { WRAPPED } else { 0 };
        self.open[start..start + 4].copy_from_slice(&header.to_le_bytes());
        self.open_rows += 1;
        self.rows += 1;
        if self.open.len() >= BLOCK {
            self.seal();
        }
    }

    fn seal(&mut self) {
        self.blocks.push_back(Block {
            bytes: self.open.as_slice().into(),
            rows: self.open_rows,
            size: None,
        });
        self.open.clear();
        self.open_rows = 0;
        while let Some(oldest) = self.blocks.front()
            && self.rows - oldest.rows >= MAX_ROWS
        {
            self.rows -= oldest.rows;
            self.blocks.pop_front();
        }
    }

    /// Compresses what is not yet compressed. Not done while output streams in,
    /// because most of a long output is dropped again before anyone sees it.
    pub fn compress(&mut self) {
        for block in self.blocks.iter_mut().rev().take_while(|block| block.size.is_none()) {
            block.size = Some(block.bytes.len());
            block.bytes = lz4_flex::block::compress(&block.bytes).into_boxed_slice();
        }
        self.open.shrink_to_fit();
    }

    /// Up to `count` rows, the first of them `offset` rows from the end.
    pub fn view(&self, offset: usize, count: usize) -> Vec<Line> {
        let first = self.rows.saturating_sub(offset);
        let mut lines = Vec::with_capacity(count);
        self.read(first, |row| {
            if lines.len() < count {
                lines.push(row.line);
            }
            lines.len() < count
        });
        lines
    }

    /// Reads rows from `first` on, until `visit` returns false.
    fn read(&self, first: usize, mut visit: impl FnMut(Row) -> bool) {
        let mut before = 0;
        for block in &self.blocks {
            if before + block.rows > first {
                let decompressed = block.size.map(|size| {
                    lz4_flex::block::decompress(&block.bytes, size).expect("we compressed it")
                });
                let bytes = decompressed.as_deref().unwrap_or(&block.bytes);
                if !read_rows(bytes, first.saturating_sub(before), &mut visit) {
                    return;
                }
            }
            before += block.rows;
        }
        read_rows(&self.open, first.saturating_sub(before), &mut visit);
    }

    /// Wraps every line again for a new width.
    pub fn resize(&mut self, width: usize) {
        if width == self.width {
            return;
        }
        let old_width = self.width;
        let mut new = Self::new(width);
        let mut line: Vec<(usize, Run)> = Vec::new();
        let mut start = 0;
        self.read(0, |row| {
            line.extend(row.line.into_iter().map(|run| (start + usize::from(run.col), run)));
            start += old_width;
            if !row.wrapped {
                new.add_line(&mut line);
                start = 0;
            }
            true
        });
        if start > 0 {
            new.add_line(&mut line);
        }
        *self = new;
    }

    /// Adds a line of any length, as the rows it takes.
    fn add_line(&mut self, line: &mut Vec<(usize, Run)>) {
        let width = self.width;
        let mut row = Line::new();
        let mut row_start = 0;
        for (mut col, run) in line.drain(..) {
            // Characters that are wide or combined are runs that stay whole.
            let whole = run.text.chars().count() != usize::from(run.width);
            let mut text = run.text.as_str();
            let mut left = usize::from(run.width);
            while left > 0 {
                let fits = (row_start + width).saturating_sub(col);
                if fits == 0 || (whole && fits < left) {
                    self.add_runs(&row, true);
                    row.clear();
                    row_start += width;
                    col = col.max(row_start);
                    // A character wider than the screen cannot be shown.
                    if whole && left > width {
                        break;
                    }
                    continue;
                }
                let part = left.min(fits);
                let split = match whole {
                    true => text.len(),
                    false => text.char_indices().nth(part).map_or(text.len(), |(index, _)| index),
                };
                let (now, later) = text.split_at(split);
                row.push(Run {
                    col: (col - row_start) as u16,
                    width: part as u16,
                    text: now.to_owned(),
                    style: run.style,
                });
                (text, col, left) = (later, col + part, left - part);
            }
        }
        self.add_runs(&row, false);
    }

    fn add_runs(&mut self, line: &Line, wrapped: bool) {
        self.add_row(wrapped, |out| {
            for run in line {
                write_run(out, run.col, run.width, &run.style, &run.text);
            }
        });
    }
}

const HAS_FG: u8 = 1 << 6;
const HAS_BG: u8 = 1 << 7;

fn write_run(out: &mut Vec<u8>, col: u16, width: u16, style: &Style, text: &str) {
    let mut bits = u8::from(style.bold)
        | u8::from(style.dim) << 1
        | u8::from(style.italic) << 2
        | u8::from(style.underline) << 3
        | u8::from(style.strikeout) << 4
        | u8::from(style.inverse) << 5;
    for (color, bit) in [(style.fg, HAS_FG), (style.bg, HAS_BG)] {
        if color != Color::Default {
            bits |= bit;
        }
    }
    out.push(bits);
    for color in [style.fg, style.bg] {
        match color {
            Color::Default => {}
            Color::Index(index) => out.extend_from_slice(&[0, index]),
            Color::Rgb(r, g, b) => out.extend_from_slice(&[1, r, g, b]),
        }
    }
    write_number(out, col.into());
    write_number(out, width.into());
    write_number(out, text.len());
    out.extend_from_slice(text.as_bytes());
}

/// Seven bits in each byte, and a mark on all but the last.
fn write_number(out: &mut Vec<u8>, mut number: usize) {
    while number >= 0x80 {
        out.push(number as u8 | 0x80);
        number >>= 7;
    }
    out.push(number as u8);
}

fn read_number(bytes: &mut &[u8]) -> usize {
    let (mut number, mut shift) = (0, 0);
    loop {
        let [byte] = take(bytes);
        number |= usize::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return number;
        }
        shift += 7;
    }
}

/// Returns false when `visit` wants no more.
fn read_rows(mut bytes: &[u8], mut skip: usize, visit: &mut impl FnMut(Row) -> bool) -> bool {
    while !bytes.is_empty() {
        let header = u32::from_le_bytes(take(&mut bytes));
        let (mut row, rest) = bytes.split_at((header & !WRAPPED) as usize);
        bytes = rest;
        if skip > 0 {
            skip -= 1;
            continue;
        }
        let mut line = Line::new();
        while !row.is_empty() {
            line.push(read_run(&mut row));
        }
        if !visit(Row { line, wrapped: header & WRAPPED != 0 }) {
            return false;
        }
    }
    true
}

fn read_run(bytes: &mut &[u8]) -> Run {
    let [bits] = take(bytes);
    let mut color = |has: u8| match bits & has {
        0 => Color::Default,
        _ => match take(bytes) {
            [0] => Color::Index(take::<1>(bytes)[0]),
            _ => {
                let [r, g, b] = take(bytes);
                Color::Rgb(r, g, b)
            }
        },
    };
    let (fg, bg) = (color(HAS_FG), color(HAS_BG));
    let (col, width) = (read_number(bytes) as u16, read_number(bytes) as u16);
    let size = read_number(bytes);
    let (text, rest) = bytes.split_at(size);
    *bytes = rest;
    let on = |bit: u8| bits & (1 << bit) != 0;
    Run {
        col,
        width,
        text: String::from_utf8_lossy(text).into_owned(),
        style: Style {
            fg,
            bg,
            bold: on(0),
            dim: on(1),
            italic: on(2),
            underline: on(3),
            strikeout: on(4),
            inverse: on(5),
        },
    }
}

fn take<const N: usize>(bytes: &mut &[u8]) -> [u8; N] {
    let (first, rest) = bytes.split_first_chunk().expect("we wrote complete rows");
    *bytes = rest;
    *first
}

#[cfg(test)]
impl History {
    pub fn bytes(&self) -> usize {
        self.open.capacity() + self.blocks.iter().map(|block| block.bytes.len()).sum::<usize>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(col: u16, width: u16, text: &str) -> Run {
        Run { col, width, text: text.into(), style: Style::default() }
    }

    fn texts(history: &History) -> Vec<String> {
        let text = |line: &Line| line.iter().map(|run| run.text.as_str()).collect::<String>();
        history.view(history.rows(), MAX_ROWS * 2).iter().map(text).collect()
    }

    #[test]
    fn styles_survive() {
        let style = Style {
            fg: Color::Rgb(1, 2, 3),
            bg: Color::Index(200),
            bold: true,
            italic: true,
            inverse: true,
            ..Style::default()
        };
        let line = vec![run(0, 2, "ab"), Run { style, ..run(5, 2, "日") }];
        let mut history = History::new(10);
        history.add_runs(&line, false);
        assert_eq!(history.view(1, 1), [line]);
        let long = vec![run(300, 300, &"x".repeat(300))];
        history.add_runs(&long, false);
        assert_eq!(history.view(1, 1), [long]);
    }

    #[test]
    fn keeps_the_newest_rows_and_finds_any_of_them() {
        let mut history = History::new(80);
        for number in 0..50_000 {
            let text = format!("line {number}");
            history.add_runs(&vec![run(0, text.len() as u16, &text)], false);
        }
        assert!((MAX_ROWS..MAX_ROWS + 3000).contains(&history.rows()));
        for _ in 0..2 {
            for offset in [1, 2, 777, 5000, 9999] {
                assert_eq!(history.view(offset, 1)[0][0].text, format!("line {}", 50_000 - offset));
            }
            history.compress();
        }
        assert_eq!(history.view(3, 10).len(), 3);
    }

    #[test]
    fn lines_wrap_again() {
        let mut history = History::new(4);
        history.add_runs(&vec![run(0, 4, "abcd")], true);
        history.add_runs(&vec![run(0, 2, "ef")], false);
        history.add_runs(&vec![], false);
        history.add_runs(&vec![run(0, 1, "x"), run(1, 2, "日")], false);
        history.resize(3);
        assert_eq!(texts(&history), ["abc", "def", "", "x日"]);
        history.resize(2);
        assert_eq!(texts(&history), ["ab", "cd", "ef", "", "x", "日"]);
        history.resize(100);
        assert_eq!(texts(&history), ["abcdef", "", "x日"]);
    }
}
