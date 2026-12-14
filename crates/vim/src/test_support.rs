//! Deterministic in-memory [`TextSource`] for tests and fuzzing.
//!
//! Supports soft-wrapped rows, wide CJK/emoji cells (with
//! `LeadingWideCharSpacer` when a wide glyph wraps), scrollback eviction and
//! OSC 133 [`SemanticZone`]s.

use std::collections::VecDeque;
use std::ops::RangeInclusive;

use unicode_width::UnicodeWidthChar;

use crate::keys::VimKey;
use crate::types::{CellView, CellWidth, GridPos, LineId, SemanticZone, TextSource};

#[derive(Clone, Debug)]
struct FakeRow {
    cells: Vec<CellView>,
    wrapped: bool,
}

/// An in-memory grid with a fixed column count.
#[derive(Clone, Debug)]
pub struct FakeTextSource {
    cols: usize,
    first_id: u64,
    rows: VecDeque<FakeRow>,
    zones: Vec<SemanticZone>,
    live_cursor: Option<GridPos>,
}

/// Shorthand for `GridPos::new(LineId(line), col)`.
pub fn gp(line: u64, col: usize) -> GridPos {
    GridPos::new(LineId(line), col)
}

impl FakeTextSource {
    /// An empty source with `cols` columns (at least 2).
    pub fn new(cols: usize) -> Self {
        Self {
            cols: cols.max(2),
            first_id: 0,
            rows: VecDeque::new(),
            zones: Vec::new(),
            live_cursor: None,
        }
    }

    /// One logical line per entry, soft-wrapped at `cols`.
    pub fn from_lines(cols: usize, lines: &[&str]) -> Self {
        let mut s = Self::new(cols);
        for l in lines {
            s.push_line(l);
        }
        s
    }

    /// Append a logical line, soft-wrapping (and placing wide-char spacers)
    /// as a terminal would. Returns the id of its first physical row.
    pub fn push_line(&mut self, text: &str) -> LineId {
        let first = self.next_id();
        let cols = self.cols;
        let mut row: Vec<CellView> = Vec::new();
        for ch in text.chars() {
            let w = UnicodeWidthChar::width(ch).unwrap_or(0);
            match w {
                0 => continue,
                2 => {
                    if row.len() + 2 > cols {
                        if row.len() + 1 == cols {
                            row.push(CellView::new(' ', CellWidth::LeadingWideCharSpacer));
                        }
                        self.push_row(std::mem::take(&mut row), true);
                    }
                    row.push(CellView::new(ch, CellWidth::WideLead));
                    row.push(CellView::new(' ', CellWidth::WideSpacer));
                }
                _ => {
                    if row.len() + 1 > cols {
                        self.push_row(std::mem::take(&mut row), true);
                    }
                    row.push(CellView::new(ch, CellWidth::Normal));
                }
            }
        }
        self.push_row(row, false);
        first
    }

    /// Append a raw physical row.
    pub fn push_row(&mut self, mut cells: Vec<CellView>, wrapped: bool) -> LineId {
        let id = self.next_id();
        cells.truncate(self.cols);
        self.rows.push_back(FakeRow { cells, wrapped });
        id
    }

    /// Simulate scrollback eviction of the `n` oldest rows.
    pub fn evict(&mut self, n: usize) {
        let n = n.min(self.rows.len());
        self.rows.drain(..n);
        self.first_id += n as u64;
    }

    pub fn add_zone(&mut self, zone: SemanticZone) {
        self.zones.push(zone);
        self.zones.sort_by_key(|z| z.prompt_start);
    }

    pub fn set_live_cursor(&mut self, pos: GridPos) {
        self.live_cursor = Some(pos);
    }

    /// Id the next pushed row will get.
    pub fn next_id(&self) -> LineId {
        LineId(self.first_id + self.rows.len() as u64)
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// Text of a physical row (spacers removed, trailing blanks kept).
    pub fn row_text(&self, id: LineId) -> String {
        self.row(id)
            .map(|r| {
                r.cells
                    .iter()
                    .filter(|c| !c.is_spacer())
                    .map(|c| c.ch)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn row(&self, id: LineId) -> Option<&FakeRow> {
        let idx = id.0.checked_sub(self.first_id)?;
        self.rows.get(usize::try_from(idx).ok()?)
    }
}

impl TextSource for FakeTextSource {
    fn cols(&self) -> usize {
        self.cols
    }

    fn line_bounds(&self) -> Option<RangeInclusive<LineId>> {
        if self.rows.is_empty() {
            None
        } else {
            Some(LineId(self.first_id)..=LineId(self.first_id + self.rows.len() as u64 - 1))
        }
    }

    fn cell(&self, pos: GridPos) -> Option<CellView> {
        if pos.col >= self.cols {
            return None;
        }
        let row = self.row(pos.line)?;
        Some(row.cells.get(pos.col).copied().unwrap_or_default())
    }

    fn row_len(&self, id: LineId) -> usize {
        self.row(id).map_or(0, |r| r.cells.len())
    }

    fn is_wrapped(&self, id: LineId) -> bool {
        self.row(id).is_some_and(|r| r.wrapped)
    }

    fn zones(&self) -> &[SemanticZone] {
        &self.zones
    }

    fn live_cursor(&self) -> GridPos {
        self.live_cursor
            .unwrap_or_else(|| match self.line_bounds() {
                Some(b) => GridPos::new(*b.end(), 0),
                None => GridPos::default(),
            })
    }
}

/// Parse Vim key notation, panicking on invalid input (test helper).
pub fn keys(notation: &str) -> Vec<VimKey> {
    VimKey::parse(notation).expect("valid key notation")
}
