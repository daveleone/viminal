//! Turning a [`Selection`] into yankable text.

use crate::effect::{Selection, SelectionKind};
use crate::text::{Doc, row_content_len};
use crate::types::{CellWidth, GridPos, LineId, TextSource};

/// Text covered by `sel` (see [`crate::VimEngine::extract_selection_text`]).
pub fn selection_text(src: &dyn TextSource, sel: &Selection) -> String {
    let doc = Doc::new(src);
    let (a, b) = sel.ordered();
    match sel.kind {
        SelectionKind::Char => {
            let (Some(pa), Some(mut pb)) = (doc.pos_or_end(a), doc.pos_or_end(b)) else {
                return String::new();
            };
            if sel.block_to_eol
                && let Some(l) = doc.line(b.line)
            {
                pb.idx = l.len();
            }
            doc.text(pa, pb, true)
        }
        SelectionKind::Line => doc.lines_text(a.line, b.line),
        SelectionKind::Block => block_text(src, sel),
    }
}

fn cell_span(src: &dyn TextSource, p: GridPos) -> usize {
    match src.cell(p) {
        Some(c) if c.width == CellWidth::WideLead => 2,
        _ => 1,
    }
}

/// Visual-block extraction: physical rows `top..=bottom`, visual columns
/// `left..=right`. Ragged rows shorter than `left` yield `""`; a wide glyph is
/// included whenever any of its cells overlaps the block; trailing spaces of
/// each row are stripped.
fn block_text(src: &dyn TextSource, sel: &Selection) -> String {
    let Some(bounds) = src.line_bounds() else {
        return String::new();
    };
    let (anchor, cursor) = (sel.anchor, sel.cursor);
    let top = anchor.line.min(cursor.line).max(*bounds.start());
    let bottom = anchor.line.max(cursor.line).min(*bounds.end());
    let left = anchor.col.min(cursor.col);
    let right = if sel.block_to_eol {
        usize::MAX
    } else {
        (anchor.col + cell_span(src, anchor) - 1).max(cursor.col + cell_span(src, cursor) - 1)
    };
    let mut rows = Vec::new();
    let mut row = top;
    while row <= bottom {
        rows.push(block_row(src, row, left, right));
        if row == LineId(u64::MAX) {
            break;
        }
        row = row.next();
    }
    rows.join("\n")
}

fn block_row(src: &dyn TextSource, row: LineId, left: usize, right: usize) -> String {
    let len = row_content_len(src, row);
    let mut s = String::new();
    if len == 0 || left >= len {
        return s;
    }
    let mut col = left;
    if col > 0
        && let Some(c) = src.cell(GridPos::new(row, col))
        && c.width == CellWidth::WideSpacer
    {
        col -= 1; // wide glyph straddles the left edge: include it whole
    }
    let end = right.min(len - 1);
    while col <= end {
        if let Some(c) = src.cell(GridPos::new(row, col))
            && !c.is_spacer()
        {
            s.push(if c.ch == '\0' { ' ' } else { c.ch });
        }
        col += 1;
    }
    let trimmed = s.trim_end_matches(' ').len();
    s.truncate(trimmed);
    s
}
