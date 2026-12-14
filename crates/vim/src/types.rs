//! Core coordinate types and the [`TextSource`] abstraction the engine reads from.

use std::ops::RangeInclusive;

/// Monotonic identifier of a *physical* terminal row.
///
/// Ids are never reused after scrollback eviction, so Vim state (cursor,
/// marks, jumplist, selections) keyed on `LineId` stays stable while output
/// streams in. Within [`TextSource::line_bounds`] ids are contiguous.
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug, Default)]
pub struct LineId(pub u64);

impl LineId {
    /// The row directly below (saturating).
    #[inline]
    pub const fn next(self) -> LineId {
        LineId(self.0.saturating_add(1))
    }

    /// The row directly above (saturating at 0).
    #[inline]
    pub const fn prev(self) -> LineId {
        LineId(self.0.saturating_sub(1))
    }

    /// Offset by a signed number of rows (saturating at both ends).
    #[inline]
    pub fn offset(self, delta: isize) -> LineId {
        if delta >= 0 {
            LineId(self.0.saturating_add(delta as u64))
        } else {
            LineId(self.0.saturating_sub(delta.unsigned_abs() as u64))
        }
    }
}

/// A cell position on the grid.
///
/// `col` is a visual cell column in `0..cols`; positions produced by the
/// engine are always normalized onto the lead cell of a wide character.
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug, Default)]
pub struct GridPos {
    pub line: LineId,
    pub col: usize,
}

impl GridPos {
    #[inline]
    pub const fn new(line: LineId, col: usize) -> Self {
        Self { line, col }
    }
}

/// Width classification of a single grid cell.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Default)]
pub enum CellWidth {
    #[default]
    Normal,
    /// Left cell of a 2-column glyph (CJK, emoji).
    WideLead,
    /// Right cell of a 2-column glyph; the cursor snaps left onto the lead.
    WideSpacer,
    /// Last column of a soft-wrapped row when a 2-column glyph did not fit and
    /// wrapped onto the next row. Never part of the logical text.
    LeadingWideCharSpacer,
}

/// A read-only view of one grid cell.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub struct CellView {
    pub ch: char,
    pub width: CellWidth,
}

impl CellView {
    #[inline]
    pub const fn new(ch: char, width: CellWidth) -> Self {
        Self { ch, width }
    }

    /// A default empty cell.
    #[inline]
    pub const fn blank() -> Self {
        Self::new(' ', CellWidth::Normal)
    }

    /// `true` for spacer cells that never carry their own character.
    #[inline]
    pub const fn is_spacer(&self) -> bool {
        matches!(
            self.width,
            CellWidth::WideSpacer | CellWidth::LeadingWideCharSpacer
        )
    }
}

impl Default for CellView {
    fn default() -> Self {
        Self::blank()
    }
}

/// An OSC 133 semantic zone (one prompt → command → output cycle).
#[derive(Clone, Eq, PartialEq, Hash, Debug)]
pub struct SemanticZone {
    pub id: u64,
    /// `OSC 133;A` — start of the prompt.
    pub prompt_start: GridPos,
    /// `OSC 133;B` — start of the user's command input.
    pub input_start: Option<GridPos>,
    /// `OSC 133;C` — first row of command output.
    pub output_start: Option<LineId>,
    /// `OSC 133;D;<exit>` — row where the command finished, plus exit code.
    pub end: Option<(LineId, i32)>,
}

/// A span of text on the grid (used by [`EditableTextSource`]).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub struct TextRange {
    pub start: GridPos,
    pub end: GridPos,
    /// Whether `end` itself is part of the range.
    pub inclusive: bool,
    /// Whether the range covers whole logical lines.
    pub linewise: bool,
}

/// Read-only random access to the terminal grid plus scrollback.
///
/// Implemented by `term` over the live terminal backend and by
/// [`crate::test_support::FakeTextSource`] in tests.
pub trait TextSource {
    /// Number of columns in a physical row.
    fn cols(&self) -> usize;
    /// `oldest_surviving ..= newest` row ids, or `None` when there are no rows.
    fn line_bounds(&self) -> Option<RangeInclusive<LineId>>;
    /// The cell at `pos`, or `None` if out of bounds.
    fn cell(&self, pos: GridPos) -> Option<CellView>;
    /// Number of occupied cells of row `id` (implementations may simply return
    /// `cols`; the engine trims trailing blanks of non-wrapped rows itself).
    fn row_len(&self, id: LineId) -> usize;
    /// `true` if row `id` soft-wraps into row `id + 1`.
    fn is_wrapped(&self, id: LineId) -> bool;
    /// OSC 133 semantic zones, ordered by `prompt_start`.
    fn zones(&self) -> &[SemanticZone];
    /// Position of the live terminal (PTY) cursor.
    fn live_cursor(&self) -> GridPos;
}

/// A mutable text source (Phase 3 inline prompt editor backed by a rope).
pub trait EditableTextSource: TextSource {
    /// Remove `range`, returning the removed text.
    fn delete_range(&mut self, range: TextRange) -> String;
    /// Insert `text` at `pos`, returning the position just after the insertion.
    fn insert_at(&mut self, pos: GridPos, text: &str) -> GridPos;
    /// Undo the last change, returning the cursor position to restore.
    fn undo(&mut self) -> Option<GridPos>;
    /// Redo the last undone change, returning the cursor position to restore.
    fn redo(&mut self) -> Option<GridPos>;
}
