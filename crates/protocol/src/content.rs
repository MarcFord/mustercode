use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    Frame(Frame),
    Transcript(Transcript),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Color {
    #[default]
    Default,
    Index(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Style {
    #[serde(skip_serializing_if = "is_default")]
    pub fg: Color,
    #[serde(skip_serializing_if = "is_default")]
    pub bg: Color,
    #[serde(skip_serializing_if = "is_default")]
    pub bold: bool,
    #[serde(skip_serializing_if = "is_default")]
    pub dim: bool,
    #[serde(skip_serializing_if = "is_default")]
    pub italic: bool,
    #[serde(skip_serializing_if = "is_default")]
    pub underline: bool,
    #[serde(skip_serializing_if = "is_default")]
    pub strikeout: bool,
    #[serde(skip_serializing_if = "is_default")]
    pub inverse: bool,
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

/// Cells that share a style. A character that is wide, or that has combining
/// marks, is always its own run, so a client can place every run by column.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub col: u16,
    /// Columns covered.
    pub width: u16,
    pub text: String,
    #[serde(flatten)]
    pub style: Style,
}

pub type Line = Vec<Run>;

/// What a terminal shows. Blank unstyled cells are left out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    pub cols: u16,
    pub rows: u16,
    pub lines: Vec<Line>,
    /// Column and row, when visible.
    pub cursor: Option<(u16, u16)>,
    /// Lines scrolled up from the newest output.
    pub offset: usize,
    /// Lines that can be scrolled to.
    pub history: usize,
    /// Arrow keys must be sent in application form.
    pub app_cursor: bool,
    /// Pasted text must be wrapped in paste markers.
    pub bracketed_paste: bool,
}

impl Frame {
    /// The visible text, one line per row.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            let start = out.len();
            let mut col = 0;
            for run in line {
                out.extend(std::iter::repeat_n(' ', run.col.saturating_sub(col).into()));
                out.push_str(&run.text);
                col = run.col + run.width;
            }
            let end = start + out[start..].trim_end().len();
            out.truncate(end);
            out.push('\n');
        }
        out
    }
}

/// Items of an ACP conversation that are new or changed since the last message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transcript {
    /// Items in the whole conversation.
    pub len: usize,
    /// Position and value of each changed item.
    pub changes: Vec<(usize, Item)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Item {
    User(String),
    Agent(String),
    Thought(String),
    Tool {
        call: String,
        title: String,
        status: String,
    },
    Permission {
        request: u64,
        title: String,
        options: Vec<PermissionOption>,
        outcome: Outcome,
    },
    /// Something the daemon says about the session.
    Note(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionOption {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Waiting,
    Chosen(String),
    Cancelled,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_text_keeps_columns() {
        let run = |col, width, text: &str| Run {
            col,
            width,
            text: text.into(),
            style: Style::default(),
        };
        let frame = Frame {
            cols: 10,
            rows: 2,
            lines: vec![vec![run(2, 2, "日"), run(5, 2, "ab")], vec![]],
            cursor: None,
            offset: 0,
            history: 0,
            app_cursor: false,
            bracketed_paste: false,
        };
        assert_eq!(frame.text(), "  日 ab\n\n");
    }
}
