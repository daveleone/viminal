//! OSC 133 semantic-zone helpers shared by motions (`[[`, `]o`, `[e`) and
//! text objects (`ic`, `io`).

use crate::text::row_content_len;
use crate::types::{GridPos, LineId, SemanticZone, TextSource};

/// Zones sorted by prompt start (robust against unsorted sources).
pub(crate) fn sorted(src: &dyn TextSource) -> Vec<&SemanticZone> {
    let mut z: Vec<&SemanticZone> = src.zones().iter().collect();
    z.sort_by_key(|z| z.prompt_start);
    z
}

/// Index into `zones` of the zone containing `line`.
pub(crate) fn containing(zones: &[&SemanticZone], line: LineId) -> Option<usize> {
    zones.iter().rposition(|z| z.prompt_start.line <= line)
}

/// Last row (inclusive) a zone may cover: the row before the next prompt.
fn zone_limit(src: &dyn TextSource, zones: &[&SemanticZone], i: usize) -> Option<LineId> {
    let bounds = src.line_bounds()?;
    let mut limit = *bounds.end();
    if let Some(next) = zones.get(i + 1)
        && next.prompt_start.line > zones[i].prompt_start.line
    {
        limit = limit.min(next.prompt_start.line.prev());
    }
    Some(limit)
}

/// Rows `(first, last)` of the command output of zone `i`, trailing blank rows
/// trimmed and clamped into the surviving scrollback.
pub(crate) fn output_rows(
    src: &dyn TextSource,
    zones: &[&SemanticZone],
    i: usize,
) -> Option<(LineId, LineId)> {
    let bounds = src.line_bounds()?;
    let z = zones[i];
    let out = z.output_start?;
    let mut last = zone_limit(src, zones, i)?;
    if let Some((end, _)) = z.end {
        let end_row = if end > out { end.prev() } else { end };
        last = last.min(end_row);
    }
    let first = out.max(*bounds.start());
    while last > first && row_content_len(src, last) == 0 {
        last = last.prev();
    }
    if first > last || last < *bounds.start() {
        return None;
    }
    Some((first, last))
}

/// Last row (inclusive) of the command text of zone `i`.
pub(crate) fn command_last_row(
    src: &dyn TextSource,
    zones: &[&SemanticZone],
    i: usize,
) -> Option<LineId> {
    let z = zones[i];
    let mut last = zone_limit(src, zones, i)?;
    if let Some(out) = z.output_start {
        if out > z.prompt_start.line {
            last = last.min(out.prev());
        } else {
            last = last.min(out);
        }
    } else if let Some((end, _)) = z.end {
        last = last.min(end);
    } else {
        last = last.min(src.live_cursor().line.max(z.prompt_start.line));
    }
    Some(last)
}

/// Clamp a zone position into the surviving scrollback.
pub(crate) fn clamp_pos(src: &dyn TextSource, pos: GridPos) -> Option<GridPos> {
    let b = src.line_bounds()?;
    if pos.line < *b.start() {
        Some(GridPos::new(*b.start(), 0))
    } else if pos.line > *b.end() {
        None
    } else {
        Some(pos)
    }
}
