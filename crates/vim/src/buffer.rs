//! Multiline prompt editor. Lines are independently editable UTF-8 chunks.
//! Internal offsets are byte boundaries, public grid positions are display cells.
use crate::{
    CellView, CellWidth, EditableTextSource, GridPos, KeyCode, KeyMod, LineId, Mode, SemanticZone,
    TextRange, TextSource, VimKey, motion,
    text::{Doc, char_class},
};
use unicode_width::UnicodeWidthChar;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BufferAction {
    None,
    Commit(String),
    Execute(String),
    Cancel,
    Bell,
}

#[derive(Clone)]
struct State {
    lines: Vec<String>,
    row: usize,
    byte: usize,
}

pub struct RopeBuffer {
    state: State,
    initial: String,
    mode: Mode,
    pending: Option<char>,
    cancel_armed: bool,
    grouping: bool,
    undo: Vec<State>,
    redo: Vec<State>,
}

fn width(c: char) -> usize {
    c.width().unwrap_or(1).max(1)
}
fn columns(s: &str) -> usize {
    s.chars().map(width).sum()
}
fn offset(s: &str, col: usize) -> usize {
    let mut end = 0;
    for (i, c) in s.char_indices() {
        end += width(c);
        if end > col {
            return i;
        }
    }
    s.len()
}
fn previous(s: &str, byte: usize) -> usize {
    s[..byte].char_indices().next_back().map_or(0, |(i, _)| i)
}
fn next(s: &str, byte: usize) -> usize {
    byte + s[byte..].chars().next().map_or(0, char::len_utf8)
}

impl RopeBuffer {
    pub fn new(initial: &str) -> Self {
        Self::with_cursor(initial, 0)
    }

    /// Create a buffer positioned at a UTF-8 character index across the `\n`-joined text.
    pub fn with_cursor(initial: &str, char_offset: usize) -> Self {
        let normalized = initial.replace("\r\n", "\n");
        let lines: Vec<String> = normalized.split('\n').map(String::from).collect();
        let mode = if normalized.is_empty() {
            Mode::Terminal
        } else {
            Mode::Normal
        };
        let mut buf = Self {
            state: State {
                lines,
                row: 0,
                byte: 0,
            },
            initial: normalized,
            mode,
            pending: None,
            cancel_armed: false,
            grouping: false,
            undo: Vec::new(),
            redo: Vec::new(),
        };
        buf.set_char_cursor(char_offset);
        buf
    }

    /// Position the cursor at a UTF-8 character offset (counting `\n` as 1 char).
    pub fn set_char_cursor(&mut self, char_offset: usize) {
        let mut remaining = char_offset;
        for (row_idx, line) in self.state.lines.iter().enumerate() {
            let line_chars = line.chars().count();
            if remaining <= line_chars {
                let byte = line
                    .char_indices()
                    .nth(remaining)
                    .map_or(line.len(), |(i, _)| i);
                self.state.row = row_idx;
                self.state.byte = byte;
                self.clamp();
                return;
            }
            // Account for the line chars plus the '\n' separator.
            remaining = remaining.saturating_sub(line_chars + 1);
        }
        let last_row = self.state.lines.len().saturating_sub(1);
        self.state.row = last_row;
        self.state.byte = self.state.lines[last_row].len();
        self.clamp();
    }

    /// Return the cursor position as a UTF-8 character offset across `\n`-joined lines.
    pub fn char_cursor(&self) -> usize {
        let mut offset = 0usize;
        for line in &self.state.lines[..self.state.row] {
            offset += line.chars().count() + 1;
        }
        offset + self.line()[..self.state.byte].chars().count()
    }
    pub fn content(&self) -> String {
        self.lines().join("\n")
    }
    pub fn lines(&self) -> &[String] {
        &self.state.lines
    }
    pub fn cursor(&self) -> (usize, usize) {
        (self.state.row, columns(&self.line()[..self.state.byte]))
    }
    pub fn mode(&self) -> Mode {
        self.mode
    }
    fn line(&self) -> &str {
        &self.lines()[self.state.row]
    }
    fn locate(&self, pos: GridPos) -> (usize, usize) {
        let row = (pos.line.0 as usize).min(self.lines().len() - 1);
        (row, offset(&self.lines()[row], pos.col))
    }
    fn clamp(&mut self) {
        if self.mode == Mode::Normal && self.state.byte == self.line().len() {
            self.state.byte = previous(self.line(), self.state.byte);
        }
    }
    fn checkpoint(&mut self) {
        if !self.grouping {
            self.undo.push(self.state.clone());
            self.redo.clear();
        }
    }
    // Replace a half-open range without rebuilding unaffected lines.
    fn splice_text(&mut self, start: (usize, usize), end: (usize, usize), text: &str) -> String {
        if start == end && text.is_empty() {
            return String::new();
        }
        self.checkpoint();
        let (r, a) = start;
        let (s, b) = end;
        let lines = &mut self.state.lines;
        let suffix = lines[s].split_off(b);
        let mut removed = lines[r].split_off(a);
        for line in lines.drain(r + 1..s + 1) {
            removed.push('\n');
            removed.push_str(&line);
        }
        let mut parts = text.split('\n');
        lines[r].push_str(parts.next().unwrap());
        let mut row = r;
        for part in parts {
            row += 1;
            lines.insert(row, part.into());
        }
        self.state.row = row;
        self.state.byte = lines[row].len();
        lines[row].push_str(&suffix);
        removed
    }
    fn type_text(&mut self, text: &str) {
        let pos = (self.state.row, self.state.byte);
        self.splice_text(pos, pos, text);
        self.grouping = true;
    }
    fn move_arrow(&mut self, code: KeyCode) {
        let (row, col) = self.cursor();
        match code {
            KeyCode::Left => self.state.byte = previous(self.line(), self.state.byte),
            KeyCode::Right => self.state.byte = next(self.line(), self.state.byte),
            KeyCode::Up | KeyCode::Down => {
                self.state.row = if code == KeyCode::Up {
                    row.saturating_sub(1)
                } else {
                    (row + 1).min(self.lines().len() - 1)
                };
                self.state.byte = offset(self.line(), col);
            }
            _ => unreachable!(),
        }
        self.clamp();
    }
    pub fn handle_key(&mut self, key: VimKey) -> BufferAction {
        use BufferAction::{Bell, Cancel, Commit, None as Done};
        let armed = std::mem::take(&mut self.cancel_armed);
        let prefix = self.pending.take();
        if key.is_escape() {
            if self.mode == Mode::Terminal {
                self.mode = Mode::Normal;
                self.grouping = false;
                self.state.byte = previous(self.line(), self.state.byte);
            } else if prefix.is_none() {
                if armed || self.content() == self.initial {
                    return Cancel;
                }
                self.cancel_armed = true;
            }
            return Done;
        }
        if key.code == KeyCode::Enter {
            if key.mods.contains(KeyMod::CTRL) && key.mods.contains(KeyMod::SHIFT) {
                return BufferAction::Execute(self.content());
            }
            if self.mode == Mode::Normal || key.mods.contains(KeyMod::CTRL) {
                return Commit(self.content());
            }
        }
        if matches!(
            key.code,
            KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right
        ) {
            self.move_arrow(key.code);
            return Done;
        }
        let r = self.state.row;
        let a = self.state.byte;
        let end = self.line().len();
        if self.mode == Mode::Terminal {
            match key.code {
                KeyCode::Enter => self.type_text("\n"),
                KeyCode::Tab => self.type_text("  "),
                KeyCode::Backspace | KeyCode::Delete => {
                    let mut start = (r, a);
                    let mut stop = start;
                    if key.code == KeyCode::Backspace {
                        if a > 0 {
                            start.1 = previous(self.line(), a);
                        } else if r > 0 {
                            start = (r - 1, self.lines()[r - 1].len());
                        }
                    } else if a < end {
                        stop.1 = next(self.line(), a);
                    } else if r + 1 < self.lines().len() {
                        stop = (r + 1, 0);
                    }
                    if start == stop {
                        return Bell;
                    }
                    self.splice_text(start, stop, "");
                    self.grouping = true;
                }
                _ => {
                    if let Some(c) = key.plain_char() {
                        self.type_text(c.encode_utf8(&mut [0; 4]));
                    } else {
                        return Bell;
                    }
                }
            }
            return Done;
        }
        if key.ctrl_char() == Some('r') {
            return if self.redo().is_some() { Done } else { Bell };
        }
        let Some(c) = key.plain_char() else {
            return Bell;
        };
        match (prefix, c) {
            (None, 'q') => return Cancel,
            (None, 'g' | 'd' | 'c') => self.pending = Some(c),
            (None, 'h') => self.move_arrow(KeyCode::Left),
            (None, 'l') => self.move_arrow(KeyCode::Right),
            (None, 'j') => self.move_arrow(KeyCode::Down),
            (None, 'k') => self.move_arrow(KeyCode::Up),
            (None, '0') => self.state.byte = 0,
            (None, '$') => self.state.byte = end,
            (None, '^') | (Some('g'), 'g') | (None, 'G') => {
                if c == 'g' {
                    self.state.row = 0;
                }
                if c == 'G' {
                    self.state.row = self.lines().len() - 1;
                }
                self.state.byte = self.line().len() - self.line().trim_start().len();
            }
            (None, 'w' | 'b' | 'e') => {
                let doc = Doc::new(self);
                let pos = doc.pos_floor(self.live_cursor()).unwrap();
                let target = match c {
                    'w' => motion::word_fwd(&doc, pos, false),
                    'b' => motion::word_back(&doc, pos, false),
                    _ => motion::word_end(&doc, pos, false),
                };
                (self.state.row, self.state.byte) = self.locate(doc.grid(target));
            }
            (None, 'i' | 'a' | 'I' | 'A' | 'o' | 'O') => {
                self.mode = Mode::Terminal;
                match c {
                    'a' => self.state.byte = next(self.line(), a),
                    'A' => self.state.byte = end,
                    'I' => self.state.byte = end - self.line().trim_start().len(),
                    'o' | 'O' => {
                        self.checkpoint();
                        self.grouping = true;
                        self.state.row += usize::from(c == 'o');
                        self.state.byte = 0;
                        self.state.lines.insert(self.state.row, String::new());
                    }
                    _ => {}
                }
            }
            (Some('d'), 'd') => {
                self.delete_range(TextRange {
                    start: self.live_cursor(),
                    end: self.live_cursor(),
                    inclusive: true,
                    linewise: true,
                });
            }
            (None, 'x' | 'D' | 'C') | (Some('c' | 'd'), 'w') => {
                let change = c == 'C' || prefix == Some('c');
                let stop = match c {
                    'x' => next(self.line(), a),
                    'w' => {
                        let tail = &self.line()[a..];
                        let Some(first) = tail.chars().next() else {
                            return Bell;
                        };
                        let class = char_class(first, false);
                        let rest = tail.trim_start_matches(|ch| char_class(ch, false) == class);
                        end - if change {
                            rest.len()
                        } else {
                            rest.trim_start().len()
                        }
                    }
                    _ => end,
                };
                if stop == a && !change {
                    return Bell;
                }
                self.splice_text((r, a), (r, stop), "");
                if change {
                    self.mode = Mode::Terminal;
                    self.grouping = stop != a;
                }
            }
            (None, 'u') => {
                if self.undo().is_none() {
                    return Bell;
                }
            }
            _ => return Bell,
        }
        self.clamp();
        Done
    }
}

impl TextSource for RopeBuffer {
    fn cols(&self) -> usize {
        self.lines()
            .iter()
            .map(|line| columns(line))
            .max()
            .unwrap_or(0)
            .max(1)
    }
    fn line_bounds(&self) -> Option<std::ops::RangeInclusive<LineId>> {
        Some(LineId(0)..=LineId(self.lines().len() as u64 - 1))
    }
    fn cell(&self, pos: GridPos) -> Option<CellView> {
        let line = self.lines().get(pos.line.0 as usize)?;
        let mut col = 0;
        for ch in line.chars() {
            let w = width(ch);
            if col == pos.col {
                return Some(CellView::new(
                    ch,
                    if w == 2 {
                        CellWidth::WideLead
                    } else {
                        CellWidth::Normal
                    },
                ));
            }
            col += w;
            if col > pos.col {
                return Some(CellView::new(' ', CellWidth::WideSpacer));
            }
        }
        None
    }
    fn row_len(&self, id: LineId) -> usize {
        self.lines()
            .get(id.0 as usize)
            .map_or(0, |line| columns(line))
    }
    fn is_wrapped(&self, _: LineId) -> bool {
        false
    }
    fn zones(&self) -> &[SemanticZone] {
        &[]
    }
    fn live_cursor(&self) -> GridPos {
        let (r, c) = self.cursor();
        GridPos::new(LineId(r as u64), c)
    }
}

impl EditableTextSource for RopeBuffer {
    fn delete_range(&mut self, range: TextRange) -> String {
        let start = self.locate(range.start.min(range.end));
        let mut end = self.locate(range.start.max(range.end));
        if range.linewise {
            self.checkpoint();
            let removed = self
                .state
                .lines
                .drain(start.0..=end.0)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
            if self.lines().is_empty() {
                self.state.lines.push(String::new());
            }
            self.state.row = start.0.min(self.lines().len() - 1);
            self.state.byte = 0;
            return removed;
        }
        if range.inclusive {
            end.1 = next(&self.lines()[end.0], end.1);
        }
        self.splice_text(start, end, "")
    }
    fn insert_at(&mut self, pos: GridPos, text: &str) -> GridPos {
        let start = self.locate(pos);
        self.splice_text(start, start, text);
        self.live_cursor()
    }
    fn undo(&mut self) -> Option<GridPos> {
        self.grouping = false;
        self.redo
            .push(std::mem::replace(&mut self.state, self.undo.pop()?));
        self.clamp();
        Some(self.live_cursor())
    }
    fn redo(&mut self) -> Option<GridPos> {
        self.grouping = false;
        self.undo
            .push(std::mem::replace(&mut self.state, self.redo.pop()?));
        self.clamp();
        Some(self.live_cursor())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{gp, keys};

    fn feed(b: &mut RopeBuffer, notation: &str) -> BufferAction {
        let mut action = BufferAction::None;
        for key in keys(notation) {
            action = b.handle_key(key);
        }
        action
    }

    #[test]
    fn insert_join_and_commit() {
        let mut b = RopeBuffer::new("");
        assert_eq!(b.mode(), Mode::Terminal);
        feed(&mut b, "a<Space>b<CR><Tab>cd<Left><BS>");
        assert_eq!(b.lines(), ["a b", "  d"]);
        feed(&mut b, "<Up><Right><Del>");
        assert_eq!(b.content(), "a b  d");
        feed(&mut b, "<CR><BS>");
        assert_eq!(b.cursor(), (0, 3));
        assert_eq!(
            feed(&mut b, "<C-Enter>"),
            BufferAction::Commit("a b  d".into())
        );
        assert_eq!(feed(&mut b, "<Esc><CR>"), BufferAction::Commit(b.content()));
        assert_eq!(feed(&mut b, "<Esc>"), BufferAction::None);
        assert_eq!(feed(&mut b, "<Esc>"), BufferAction::Cancel);
    }

    #[test]
    fn normal_motions_and_cancel() {
        let mut b = RopeBuffer::new("   one two\nnext\nlast");
        assert_eq!(b.mode(), Mode::Normal);
        for (command, pos) in [
            ("^", (0, 3)),
            ("w", (0, 7)),
            ("e", (0, 9)),
            ("b", (0, 7)),
            ("0l", (0, 1)),
            ("jh", (1, 0)),
            ("k$", (0, 9)),
            ("G", (2, 0)),
            ("gg", (0, 3)),
        ] {
            feed(&mut b, command);
            assert_eq!(b.cursor(), pos, "{command}");
        }
        assert_eq!(feed(&mut b, "<Esc>"), BufferAction::Cancel);
        assert_eq!(feed(&mut b, "xq"), BufferAction::Cancel);
    }

    #[test]
    fn edits_are_individually_undoable() {
        for (command, expected) in [
            ("i!<Esc>", "!one two"),
            ("a!<Esc>", "o!ne two"),
            ("A!<Esc>", "one two!"),
            ("I!<Esc>", "!one two"),
            ("oabc<Esc>", "one two\nabc"),
            ("Oabc<Esc>", "abc\none two"),
            ("x", "ne two"),
            ("dd", ""),
            ("D", ""),
            ("Cabc<Esc>", "abc"),
            ("dw", "two"),
            ("cwabc<Esc>", "abc two"),
        ] {
            let mut b = RopeBuffer::new("one two");
            feed(&mut b, command);
            assert_eq!(b.content(), expected, "{command}");
            feed(&mut b, "u");
            assert_eq!(b.content(), "one two", "{command}");
            feed(&mut b, "<C-r>");
            assert_eq!(b.content(), expected, "{command}");
            assert_eq!(feed(&mut b, "ux<C-r>"), BufferAction::Bell);
        }
    }

    #[test]
    fn grid_edits_use_display_columns() {
        let mut b = RopeBuffer::new("a\u{754c}b\nlast");
        assert_eq!(b.cell(gp(0, 2)).unwrap().width, CellWidth::WideSpacer);
        assert_eq!(b.row_len(LineId(0)), 4);
        feed(&mut b, "ll");
        assert_eq!(b.cursor(), (0, 3));
        assert_eq!(
            b.delete_range(TextRange {
                start: gp(0, 1),
                end: gp(1, 0),
                inclusive: true,
                linewise: false
            }),
            "\u{754c}b\nl"
        );
        assert_eq!(b.content(), "aast");
        assert_eq!(b.insert_at(gp(0, 1), "\u{754c}\nb"), gp(1, 1));
        assert_eq!(b.content(), "a\u{754c}\nbast");
        feed(&mut b, "Gdd");
        assert_eq!(b.content(), "a\u{754c}");
    }

    #[test]
    fn char_cursor_round_trips_multiline_utf8_and_execute() {
        let text = "echo \u{754c}ab\nnext line";
        // 'e'(0) 'c'(1) 'h'(2) 'o'(3) ' '(4) '界'(5) 'a'(6) 'b'(7) '\n'(8) 'n'(9) 'e'(10)
        let mut b = RopeBuffer::with_cursor(text, 10);
        assert_eq!(b.mode(), Mode::Normal);
        assert_eq!(b.cursor(), (1, 1));
        assert_eq!(b.char_cursor(), 10);

        let b_wide = RopeBuffer::with_cursor(text, 6);
        assert_eq!(b_wide.cursor(), (0, 7)); // display col after 2-cell '界'
        assert_eq!(b_wide.char_cursor(), 6);

        let action = b.handle_key(VimKey::new(KeyCode::Enter, KeyMod::CTRL | KeyMod::SHIFT));
        assert_eq!(action, BufferAction::Execute(text.into()));
    }
}
