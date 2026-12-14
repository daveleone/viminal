//! Soft-wrap aware logical-line stitching, cursor normalization and a cached
//! character-stream view (`Doc`) used by motions, text objects and search.

use std::cell::RefCell;
use std::rc::Rc;

use crate::types::{CellView, CellWidth, GridPos, LineId, TextSource};

/// Character classes for word motions (`iskeyword` semantics).
pub(crate) const BLANK: u8 = 0;
pub(crate) const PUNCT: u8 = 1;
pub(crate) const WORD: u8 = 2;
/// The newline position of an empty logical line (a "word" for `w`/`b`).
pub(crate) const EMPTY: u8 = 3;

/// Classify a character: small words split keyword vs punctuation, WORDs only
/// split on whitespace.
#[inline]
pub(crate) fn char_class(c: char, big: bool) -> u8 {
    if c.is_whitespace() || c == '\0' {
        BLANK
    } else if big || c.is_alphanumeric() || c == '_' {
        WORD
    } else {
        PUNCT
    }
}

#[inline]
fn is_blank_cell(c: &CellView) -> bool {
    c.width == CellWidth::LeadingWideCharSpacer
        || (c.width == CellWidth::Normal && (c.ch == ' ' || c.ch == '\0'))
}

/// Number of meaningful cells of a physical row.
///
/// Non-wrapped rows have their trailing default-empty cells trimmed (so `$`
/// lands on the last real character); wrapped rows only lose a trailing
/// [`CellWidth::LeadingWideCharSpacer`].
pub fn row_content_len(src: &dyn TextSource, id: LineId) -> usize {
    let cols = src.cols();
    let wrapped = src.is_wrapped(id);
    let mut n = src.row_len(id).min(cols);
    while n > 0 {
        let trim = match src.cell(GridPos::new(id, n - 1)) {
            None => true,
            Some(c) if wrapped => c.width == CellWidth::LeadingWideCharSpacer,
            Some(c) => is_blank_cell(&c),
        };
        if !trim {
            break;
        }
        n -= 1;
    }
    n
}

/// Clamp `pos` into the source and normalize it onto a character cell.
///
/// 1. Clamps the line into `line_bounds()`.
/// 2. Clamps the column into the row's content (`len - 1`, or `len` when
///    `allow_past_end`).
/// 3. Snaps a `WideSpacer` left onto its `WideLead`.
/// 4. Moves off a `LeadingWideCharSpacer` onto the next row's first cell (or
///    left when there is no continuation row).
pub fn clamp_and_normalize(src: &dyn TextSource, pos: GridPos, allow_past_end: bool) -> GridPos {
    let Some(bounds) = src.line_bounds() else {
        return GridPos::new(pos.line, 0);
    };
    let (first, last) = (*bounds.start(), *bounds.end());
    let line = pos.line.clamp(first, last);
    let len = row_content_len(src, line);
    let mut max = if allow_past_end {
        len
    } else {
        len.saturating_sub(1)
    };
    max = max.min(src.cols().saturating_sub(1));
    let mut col = pos.col.min(max);
    if let Some(cell) = src.cell(GridPos::new(line, col)) {
        match cell.width {
            CellWidth::WideSpacer => col = col.saturating_sub(1),
            CellWidth::LeadingWideCharSpacer => {
                if line < last && src.is_wrapped(line) {
                    return GridPos::new(line.next(), 0);
                }
                col = col.saturating_sub(1);
            }
            _ => {}
        }
    }
    GridPos::new(line, col)
}

/// Consecutive soft-wrapped physical rows stitched into one character stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogicalLine {
    /// First physical row.
    pub first: LineId,
    /// Last physical row (not wrapped).
    pub last: LineId,
    /// Characters, with spacer cells removed and trailing blanks trimmed.
    pub chars: Vec<char>,
    /// `pos_map[i]` is the lead cell of `chars[i]`.
    pub pos_map: Vec<GridPos>,
    /// `wide[i]` is `true` when `chars[i]` occupies two cells.
    pub wide: Vec<bool>,
}

impl LogicalLine {
    /// Stitch the logical line containing physical row `line`.
    pub fn at(src: &dyn TextSource, line: LineId) -> Option<Self> {
        let bounds = src.line_bounds()?;
        let (start, end) = (*bounds.start(), *bounds.end());
        if line < start || line > end {
            return None;
        }
        let mut first = line;
        while first > start && src.is_wrapped(first.prev()) {
            first = first.prev();
        }
        let mut last = line;
        while last < end && src.is_wrapped(last) {
            last = last.next();
        }
        let mut chars = Vec::new();
        let mut pos_map = Vec::new();
        let mut wide = Vec::new();
        let mut id = first;
        loop {
            let len = row_content_len(src, id);
            for col in 0..len {
                let p = GridPos::new(id, col);
                let Some(cell) = src.cell(p) else { continue };
                if cell.is_spacer() {
                    continue;
                }
                chars.push(if cell.ch == '\0' { ' ' } else { cell.ch });
                pos_map.push(p);
                wide.push(cell.width == CellWidth::WideLead);
            }
            if id >= last {
                break;
            }
            id = id.next();
        }
        Some(Self {
            first,
            last,
            chars,
            pos_map,
            wide,
        })
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.chars.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    /// The logical text.
    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    /// Whether physical row `id` belongs to this logical line.
    #[inline]
    pub fn contains_row(&self, id: LineId) -> bool {
        self.first <= id && id <= self.last
    }

    /// Index of the character at or before `pos` (0 for an empty line).
    pub fn index_of(&self, pos: GridPos) -> usize {
        let k = self.pos_map.partition_point(|p| *p <= pos);
        k.saturating_sub(1)
    }

    /// Like [`index_of`](Self::index_of) but returns `len()` when `pos` lies
    /// past the last character (the newline position).
    pub fn index_of_or_end(&self, pos: GridPos) -> usize {
        if self.is_empty() {
            return 0;
        }
        let k = self.pos_map.partition_point(|p| *p <= pos);
        if k == 0 {
            return 0;
        }
        let i = k - 1;
        if i + 1 == self.len() {
            let last = self.pos_map[i];
            let w = if self.wide[i] { 2 } else { 1 };
            if pos.line > last.line || pos.col >= last.col + w {
                return self.len();
            }
        }
        i
    }

    /// Index of the first character at or after `pos` (may be `len()`).
    pub fn index_ceil(&self, pos: GridPos) -> usize {
        self.pos_map.partition_point(|p| *p < pos)
    }

    /// Index of the first non-blank character (Vim `^`).
    pub fn first_non_blank(&self) -> usize {
        self.chars
            .iter()
            .position(|c| !c.is_whitespace())
            .unwrap_or(self.len().saturating_sub(1))
    }

    /// Index of the last non-blank character (Vim `g_`).
    pub fn last_non_blank(&self) -> usize {
        self.chars
            .iter()
            .rposition(|c| !c.is_whitespace())
            .unwrap_or(0)
    }

    /// Grid position of character `idx` (clamped onto the last character).
    pub fn grid(&self, idx: usize) -> GridPos {
        if self.is_empty() {
            GridPos::new(self.first, 0)
        } else {
            self.pos_map[idx.min(self.len() - 1)]
        }
    }
}

/// A position in the logical character stream: `idx == len` is the virtual
/// newline at the end of the logical line.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct TextPos {
    pub first: LineId,
    pub idx: usize,
}

const DOC_CACHE: usize = 64;

/// Cached logical-line view over a [`TextSource`].
pub(crate) struct Doc<'a> {
    pub src: &'a dyn TextSource,
    bounds: Option<(LineId, LineId)>,
    cache: RefCell<Vec<Rc<LogicalLine>>>,
}

impl<'a> Doc<'a> {
    pub fn new(src: &'a dyn TextSource) -> Self {
        let bounds = src.line_bounds().map(|r| (*r.start(), *r.end()));
        Self {
            src,
            bounds,
            cache: RefCell::new(Vec::new()),
        }
    }

    #[inline]
    pub fn bounds(&self) -> Option<(LineId, LineId)> {
        self.bounds
    }

    /// The logical line containing physical row `row`.
    pub fn line(&self, row: LineId) -> Option<Rc<LogicalLine>> {
        let (s, e) = self.bounds?;
        if row < s || row > e {
            return None;
        }
        if let Some(l) = self.cache.borrow().iter().find(|l| l.contains_row(row)) {
            return Some(l.clone());
        }
        let l = Rc::new(LogicalLine::at(self.src, row)?);
        let mut cache = self.cache.borrow_mut();
        if cache.len() >= DOC_CACHE {
            cache.clear();
        }
        cache.push(l.clone());
        Some(l)
    }

    pub fn next_line(&self, l: &LogicalLine) -> Option<Rc<LogicalLine>> {
        let (_, e) = self.bounds?;
        if l.last >= e {
            None
        } else {
            self.line(l.last.next())
        }
    }

    pub fn prev_line(&self, l: &LogicalLine) -> Option<Rc<LogicalLine>> {
        let (s, _) = self.bounds?;
        if l.first <= s {
            None
        } else {
            self.line(l.first.prev())
        }
    }

    /// Character at or before `g`.
    pub fn pos_floor(&self, g: GridPos) -> Option<TextPos> {
        let l = self.line(g.line)?;
        Some(TextPos {
            first: l.first,
            idx: l.index_of(g),
        })
    }

    /// Character at `g`, or the newline position when `g` is past the end.
    pub fn pos_or_end(&self, g: GridPos) -> Option<TextPos> {
        let l = self.line(g.line)?;
        Some(TextPos {
            first: l.first,
            idx: l.index_of_or_end(g),
        })
    }

    /// First character at or after `g` (possibly the newline position).
    pub fn pos_ceil(&self, g: GridPos) -> Option<TextPos> {
        let l = self.line(g.line)?;
        Some(TextPos {
            first: l.first,
            idx: l.index_ceil(g),
        })
    }

    /// Grid position for a stream position (newline → last character).
    pub fn grid(&self, p: TextPos) -> GridPos {
        match self.line(p.first) {
            Some(l) => l.grid(p.idx),
            None => GridPos::new(p.first, 0),
        }
    }

    pub fn char_at(&self, p: TextPos) -> Option<char> {
        self.line(p.first)?.chars.get(p.idx).copied()
    }

    pub fn next(&self, p: TextPos) -> Option<TextPos> {
        let l = self.line(p.first)?;
        if p.idx < l.len() {
            return Some(TextPos {
                first: p.first,
                idx: p.idx + 1,
            });
        }
        let n = self.next_line(&l)?;
        Some(TextPos {
            first: n.first,
            idx: 0,
        })
    }

    pub fn prev(&self, p: TextPos) -> Option<TextPos> {
        if p.idx > 0 {
            let l = self.line(p.first)?;
            return Some(TextPos {
                first: p.first,
                idx: (p.idx - 1).min(l.len()),
            });
        }
        let l = self.line(p.first)?;
        let pl = self.prev_line(&l)?;
        Some(TextPos {
            first: pl.first,
            idx: pl.len(),
        })
    }

    /// Word class at a stream position.
    pub fn cls(&self, p: TextPos, big: bool) -> u8 {
        match self.line(p.first) {
            Some(l) => match l.chars.get(p.idx) {
                Some(&c) => char_class(c, big),
                None if l.is_empty() => EMPTY,
                None => BLANK,
            },
            None => BLANK,
        }
    }

    /// Text from `a` to `b` (newline positions become `'\n'`).
    pub fn text(&self, a: TextPos, b: TextPos, inclusive: bool) -> String {
        let mut out = String::new();
        let mut p = a;
        loop {
            if p > b || (!inclusive && p == b) {
                break;
            }
            out.push(self.char_at(p).unwrap_or('\n'));
            match self.next(p) {
                Some(n) => p = n,
                None => break,
            }
        }
        out
    }

    /// Whole logical lines covering rows `r0..=r1`, each followed by `'\n'`.
    pub fn lines_text(&self, r0: LineId, r1: LineId) -> String {
        let mut out = String::new();
        let Some(mut l) = self.line(r0) else {
            return out;
        };
        loop {
            out.extend(l.chars.iter());
            out.push('\n');
            if l.last >= r1 {
                break;
            }
            match self.next_line(&l) {
                Some(n) => l = n,
                None => break,
            }
        }
        out
    }
}
