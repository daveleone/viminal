//! Reusable zero-allocation RenderSnapshot + `vim::TextSource` adapter over `Term`.

use std::hash::{Hash, Hasher};
use std::ops::RangeInclusive;

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::Flags as AlacFlags;
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::CursorShape;
use bitflags::bitflags;
use vim::{CellView, CellWidth, GridPos, LineId, SemanticZone, TextSource};

use crate::color::{Palette, RgbColor};

bitflags! {
    #[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
    pub struct CellFlags: u16 {
        const BOLD                    = 1 << 0;
        const ITALIC                  = 1 << 1;
        const DIM                     = 1 << 2;
        const UNDERLINE               = 1 << 3;
        const DOUBLE_UNDERLINE        = 1 << 4;
        const UNDERCURL               = 1 << 5;
        const DOTTED_UNDERLINE        = 1 << 6;
        const DASHED_UNDERLINE        = 1 << 7;
        const STRIKEOUT               = 1 << 8;
        const HIDDEN                  = 1 << 9;
        const WIDE_CHAR               = 1 << 10;
        const WIDE_CHAR_SPACER        = 1 << 11;
        const LEADING_WIDE_SPACER     = 1 << 12;
        const WRAPLINE                = 1 << 13;
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CursorShapeKind {
    Block,
    Underline,
    Beam,
    HollowBlock,
    Hidden,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CursorSnapshot {
    /// Viewport-relative row (if cursor is currently visible in the scrolled viewport).
    pub viewport_row: Option<usize>,
    pub col: usize,
    pub shape: CursorShapeKind,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SnapshotCell {
    pub ch: char,
    pub hyperlink: Option<u32>,
    pub fg: RgbColor,
    pub bg: RgbColor,
    pub underline_color: Option<RgbColor>,
    pub flags: CellFlags,
    pub zw_offset: u32,
    pub zw_len: u16,
}

/// Double-bufferable flat snapshot copied under `FairMutex` in <0.15ms.
#[derive(Clone, Debug, Default)]
pub struct RenderSnapshot {
    pub cols: usize,
    pub rows: usize,
    pub display_offset: usize,
    pub history_size: usize,
    pub cells: Vec<SnapshotCell>,
    pub hyperlinks: Vec<String>,
    pub zerowidth_pool: Vec<char>,
    pub row_hashes: Vec<u64>,
    pub cursor: Option<CursorSnapshot>,
    pub mode: TermMode,
    pub default_bg: RgbColor,
    pub default_fg: RgbColor,
}

impl Default for RgbColor {
    fn default() -> Self {
        Self::rgb(0, 0, 0)
    }
}

impl RenderSnapshot {
    pub fn hyperlink_at(&self, row: usize, col: usize) -> Option<&str> {
        if row >= self.rows || col >= self.cols {
            return None;
        }
        let index = self.cells.get(row * self.cols + col)?.hyperlink?;
        self.hyperlinks.get(index as usize).map(String::as_str)
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// True if an in-band TUI protocol indicates an interactive full-screen/TUI app (works over SSH/WSL).
    pub fn tui_active(&self) -> bool {
        self.mode.intersects(
            TermMode::ALT_SCREEN
                | TermMode::KITTY_KEYBOARD_PROTOCOL
                | TermMode::MOUSE_MODE
                | TermMode::APP_CURSOR,
        )
    }

    #[inline]
    pub fn row_cells(&self, row: usize) -> &[SnapshotCell] {
        let start = row * self.cols;
        &self.cells[start..start + self.cols]
    }

    #[inline]
    pub fn zerowidth(&self, cell: &SnapshotCell) -> &[char] {
        if cell.zw_len == 0 {
            &[]
        } else {
            let start = cell.zw_offset as usize;
            &self.zerowidth_pool[start..start + cell.zw_len as usize]
        }
    }

    /// Convert a `LineId` into a viewport-relative row index `0..self.rows`, if currently visible.
    pub fn line_id_to_viewport_row(&self, line_id: LineId) -> Option<usize> {
        let top_id = self.history_size.saturating_sub(self.display_offset) as u64;
        let offset = line_id.0.checked_sub(top_id)? as usize;
        if offset < self.rows {
            Some(offset)
        } else {
            None
        }
    }
}

/// Copy the visible viewport of `Term` into a reusable `RenderSnapshot`.
pub fn populate_snapshot<T: alacritty_terminal::event::EventListener>(
    term: &Term<T>,
    palette: &Palette,
    out: &mut RenderSnapshot,
) {
    populate_snapshot_with_contrast(term, palette, 1.0, out);
}

pub fn populate_snapshot_with_contrast<T: alacritty_terminal::event::EventListener>(
    term: &Term<T>,
    palette: &Palette,
    min_contrast: f32,
    out: &mut RenderSnapshot,
) {
    let grid = term.grid();
    let cols = grid.columns();
    let rows = grid.screen_lines();
    let display_offset = grid.display_offset();
    let history_size = grid.history_size();
    let term_colors = term.colors();
    let mode = *term.mode();

    out.cols = cols;
    out.rows = rows;
    out.display_offset = display_offset;
    out.history_size = history_size;
    out.mode = mode;
    out.default_bg = palette.background;
    out.default_fg = palette.foreground;

    out.cells.clear();
    out.hyperlinks.clear();
    out.cells.reserve(rows * cols);
    out.zerowidth_pool.clear();
    out.row_hashes.clear();
    out.row_hashes.reserve(rows);

    for viewport_row in 0..rows {
        let line_idx = Line(viewport_row as i32 - display_offset as i32);
        let row = &grid[line_idx];
        let mut hasher = FnvHasher::new();
        let mut previous_link: Option<u32> = None;

        for col in 0..cols {
            let cell = &row[Column(col)];
            let af = cell.flags;

            let bold_bright = af.contains(AlacFlags::BOLD);
            let mut fg = palette.resolve(cell.fg, term_colors, bold_bright);
            let mut bg = palette.resolve(cell.bg, term_colors, false);

            if af.contains(AlacFlags::DIM) {
                fg = fg.dim();
            }
            if af.contains(AlacFlags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if af.contains(AlacFlags::HIDDEN) {
                fg = bg;
            } else if min_contrast > 1.0 && cell.c != ' ' {
                fg = fg.ensure_min_contrast(bg, min_contrast);
            }

            let underline_color = cell
                .underline_color()
                .map(|c| palette.resolve(c, term_colors, false));

            let mut flags = CellFlags::empty();
            if af.contains(AlacFlags::BOLD) {
                flags |= CellFlags::BOLD;
            }
            if af.contains(AlacFlags::ITALIC) {
                flags |= CellFlags::ITALIC;
            }
            if af.contains(AlacFlags::DIM) {
                flags |= CellFlags::DIM;
            }
            if af.contains(AlacFlags::UNDERLINE) {
                flags |= CellFlags::UNDERLINE;
            }
            if af.contains(AlacFlags::DOUBLE_UNDERLINE) {
                flags |= CellFlags::DOUBLE_UNDERLINE;
            }
            if af.contains(AlacFlags::UNDERCURL) {
                flags |= CellFlags::UNDERCURL;
            }
            if af.contains(AlacFlags::DOTTED_UNDERLINE) {
                flags |= CellFlags::DOTTED_UNDERLINE;
            }
            if af.contains(AlacFlags::DASHED_UNDERLINE) {
                flags |= CellFlags::DASHED_UNDERLINE;
            }
            if af.contains(AlacFlags::STRIKEOUT) {
                flags |= CellFlags::STRIKEOUT;
            }
            if af.contains(AlacFlags::HIDDEN) {
                flags |= CellFlags::HIDDEN;
            }
            if af.contains(AlacFlags::WIDE_CHAR) {
                flags |= CellFlags::WIDE_CHAR;
            }
            if af.contains(AlacFlags::WIDE_CHAR_SPACER) {
                flags |= CellFlags::WIDE_CHAR_SPACER;
            }
            if af.contains(AlacFlags::LEADING_WIDE_CHAR_SPACER) {
                flags |= CellFlags::LEADING_WIDE_SPACER;
            }
            if af.contains(AlacFlags::WRAPLINE) {
                flags |= CellFlags::WRAPLINE;
            }

            let (zw_offset, zw_len) = if let Some(zw) = cell.zerowidth() {
                let offset = out.zerowidth_pool.len() as u32;
                out.zerowidth_pool.extend_from_slice(zw);
                (offset, zw.len() as u16)
            } else {
                (0, 0)
            };

            let hyperlink = cell.hyperlink().map(|link| {
                let uri = link.uri();
                if let Some(i) = previous_link
                    && out.hyperlinks[i as usize] == uri
                {
                    return i;
                }
                // A new frame may reuse an index for a different URI.
                uri.hash(&mut hasher);
                out.hyperlinks
                    .iter()
                    .position(|old| old == uri)
                    .unwrap_or_else(|| {
                        out.hyperlinks.push(uri.to_owned());
                        out.hyperlinks.len() - 1
                    }) as u32
            });
            previous_link = hyperlink;
            let snap = SnapshotCell {
                hyperlink,
                ch: cell.c,
                fg,
                bg,
                underline_color,
                flags,
                zw_offset,
                zw_len,
            };

            (snap.ch as u32).hash(&mut hasher);
            snap.fg.to_u32_rgb().hash(&mut hasher);
            snap.bg.to_u32_rgb().hash(&mut hasher);
            snap.flags.bits().hash(&mut hasher);
            snap.hyperlink.hash(&mut hasher);
            if zw_len > 0 {
                out.zerowidth_pool[zw_offset as usize..zw_offset as usize + zw_len as usize]
                    .hash(&mut hasher);
            }

            out.cells.push(snap);
        }

        out.row_hashes.push(hasher.finish());
    }

    let renderable_cursor = term.renderable_content().cursor;
    let cursor_vp_row = (renderable_cursor.point.line.0 + display_offset as i32)
        .try_into()
        .ok()
        .filter(|&r: &usize| r < rows);
    let shape = if !mode.contains(TermMode::SHOW_CURSOR) {
        CursorShapeKind::Hidden
    } else {
        match renderable_cursor.shape {
            CursorShape::Block => CursorShapeKind::Block,
            CursorShape::Underline => CursorShapeKind::Underline,
            CursorShape::Beam => CursorShapeKind::Beam,
            CursorShape::HollowBlock => CursorShapeKind::HollowBlock,
            CursorShape::Hidden => CursorShapeKind::Hidden,
        }
    };

    out.cursor = Some(CursorSnapshot {
        viewport_row: cursor_vp_row,
        col: renderable_cursor.point.column.0,
        shape,
    });
}

/// Zero-copy `vim::TextSource` adapter borrowing `&Term<T>` under the lock.
pub struct TermTextSource<'a, T> {
    term: &'a Term<T>,
    zones: &'a [SemanticZone],
    bounds: Option<RangeInclusive<LineId>>,
}

impl<'a, T> TermTextSource<'a, T> {
    pub fn new(term: &'a Term<T>, zones: &'a [SemanticZone]) -> Self {
        let bounds = compute_line_bounds(term);
        Self {
            term,
            zones,
            bounds,
        }
    }

    fn history_size(&self) -> u64 {
        self.term.grid().history_size() as u64
    }

    pub fn line_to_id(&self, line: Line) -> LineId {
        let idx = self.history_size() as i64 + line.0 as i64;
        LineId(idx.max(0) as u64)
    }

    pub fn id_to_line(&self, id: LineId) -> Option<Line> {
        let bounds = self.bounds.as_ref()?;
        if !bounds.contains(&id) {
            return None;
        }
        let line = id.0 as i64 - self.history_size() as i64;
        Some(Line(line as i32))
    }
}

fn compute_line_bounds<T>(term: &Term<T>) -> Option<RangeInclusive<LineId>> {
    let grid = term.grid();
    let history = grid.history_size() as u64;
    let screen = grid.screen_lines() as u64;
    let total = history + screen;
    if total == 0 {
        return None;
    }
    let max_id = total - 1;
    // Inside alt-screen TUIs (nvim/htop), every screen row is navigable.
    if term.mode().contains(TermMode::ALT_SCREEN) {
        return Some(LineId(0)..=LineId(max_id));
    }
    // Outside alt-screen, trim both leading empty startup scrollback rows AND
    // trailing unprinted blank screen rows below the prompt / last content
    // so Normal/Scroll mode never jumps into empty phantom rows.
    let live_line = ((history as i64 + grid.cursor.point.line.0 as i64).max(0) as u64).min(max_id);
    let cols = grid.columns();
    let row_has_content = |id: u64| -> bool {
        let line = Line((id as i64 - history as i64) as i32);
        let row = &grid[line];
        (0..cols).any(|c| {
            let cell = &row[Column(c)];
            cell.c != ' '
                || cell.zerowidth().is_some()
                || cell.flags.contains(AlacFlags::WIDE_CHAR_SPACER)
        })
    };

    let mut first = 0u64;
    while first < live_line && !row_has_content(first) {
        first += 1;
    }

    let mut last = max_id;
    while last > live_line && !row_has_content(last) {
        last -= 1;
    }
    Some(LineId(first)..=LineId(last))
}

impl<'a, T> TextSource for TermTextSource<'a, T> {
    fn cols(&self) -> usize {
        self.term.grid().columns()
    }

    fn line_bounds(&self) -> Option<RangeInclusive<LineId>> {
        self.bounds.clone()
    }

    fn cell(&self, pos: GridPos) -> Option<CellView> {
        let line = self.id_to_line(pos.line)?;
        let grid = self.term.grid();
        if pos.col >= grid.columns() {
            return None;
        }
        let c = &grid[Point::new(line, Column(pos.col))];
        let width = if c.flags.contains(AlacFlags::WIDE_CHAR) {
            CellWidth::WideLead
        } else if c.flags.contains(AlacFlags::WIDE_CHAR_SPACER) {
            CellWidth::WideSpacer
        } else if c.flags.contains(AlacFlags::LEADING_WIDE_CHAR_SPACER) {
            CellWidth::LeadingWideCharSpacer
        } else {
            CellWidth::Normal
        };
        Some(CellView { ch: c.c, width })
    }

    fn row_len(&self, id: LineId) -> usize {
        let Some(line) = self.id_to_line(id) else {
            return 0;
        };
        let grid = self.term.grid();
        let row = &grid[line];
        let cols = grid.columns();
        if cols > 0 && row[Column(cols - 1)].flags.contains(AlacFlags::WRAPLINE) {
            return cols;
        }
        let mut len = cols;
        while len > 0 {
            let cell = &row[Column(len - 1)];
            if cell.c == ' '
                && cell.zerowidth().is_none()
                && !cell.flags.contains(AlacFlags::WIDE_CHAR_SPACER)
            {
                len -= 1;
            } else {
                break;
            }
        }
        len
    }

    fn is_wrapped(&self, id: LineId) -> bool {
        let Some(line) = self.id_to_line(id) else {
            return false;
        };
        let grid = self.term.grid();
        let cols = grid.columns();
        cols > 0
            && grid[line][Column(cols - 1)]
                .flags
                .contains(AlacFlags::WRAPLINE)
    }

    fn zones(&self) -> &[SemanticZone] {
        self.zones
    }

    fn live_cursor(&self) -> GridPos {
        let pt = self.term.grid().cursor.point;
        GridPos {
            line: self.line_to_id(pt.line),
            col: pt.column.0,
        }
    }
}

struct FnvHasher(u64);

impl FnvHasher {
    fn new() -> Self {
        Self(0xcbf29ce484222325)
    }
}

impl Hasher for FnvHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(0x100000001b3);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::Config as TermConfig;
    use alacritty_terminal::vte::ansi::Processor;

    struct SimpleSize(usize, usize);
    impl Dimensions for SimpleSize {
        fn total_lines(&self) -> usize {
            self.1
        }
        fn screen_lines(&self) -> usize {
            self.1
        }
        fn columns(&self) -> usize {
            self.0
        }
    }

    #[test]
    fn osc8_links_are_deduplicated_and_reset() {
        let mut term = Term::new(TermConfig::default(), &SimpleSize(20, 2), VoidListener);
        let mut parser: Processor = Processor::new();
        let mut out = RenderSnapshot::new();
        let palette = Palette::default();
        for uri in ["https://one", "https://two"] {
            let input = format!(
                "\r\x1b]8;;{uri}\x07ab\x1b]8;;https://other\x07c\x1b]8;;{uri}\x07d\x1b]8;;\x07e"
            );
            parser.advance(&mut term, input.as_bytes());
            let old = out.row_hashes.first().copied();
            populate_snapshot(&term, &palette, &mut out);
            assert_ne!(old, Some(out.row_hashes[0]));
            assert_eq!(out.hyperlinks, [uri, "https://other"]);
            assert_eq!(out.hyperlink_at(0, 1), Some(uri));
            assert_eq!(out.hyperlink_at(0, 3), Some(uri));
            assert_eq!(out.hyperlink_at(0, 4), None);
            assert_eq!(out.hyperlink_at(0, 20), None);
        }
        parser.advance(&mut term, b"\x1b[2J");
        populate_snapshot(&term, &palette, &mut out);
        assert!(out.hyperlinks.is_empty());
    }

    #[test]
    fn contrast_applies_only_to_visible_glyphs() {
        let mut term = Term::new(TermConfig::default(), &SimpleSize(20, 2), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, b"\x1b[30;40mX \x1b[8mY");
        let mut out = RenderSnapshot::new();
        let palette = Palette::default();
        populate_snapshot(&term, &palette, &mut out);
        assert_eq!(out.cells[0].fg, out.cells[0].bg);
        populate_snapshot_with_contrast(&term, &palette, 4.5, &mut out);
        assert!(out.cells[0].fg.contrast_ratio(out.cells[0].bg) >= 4.5);
        for cell in &out.cells[1..3] {
            assert_eq!(cell.fg, cell.bg);
        }
        assert_eq!(out.hyperlinks.capacity(), 0);
    }

    #[test]
    fn line_bounds_trims_leading_and_trailing_blank_rows() {
        let mut term = Term::new(TermConfig::default(), &SimpleSize(40, 10), VoidListener);
        let mut parser: Processor = Processor::new();
        // Two blank lines, then a prompt on row 2, with rows 3..9 empty below
        parser.advance(&mut term, b"\r\n\r\nPS C:\\> ");
        let src = TermTextSource::new(&term, &[]);
        assert_eq!(src.line_bounds(), Some(LineId(2)..=LineId(2)));
        assert_eq!(src.live_cursor(), GridPos::new(LineId(2), 8));
    }
}
