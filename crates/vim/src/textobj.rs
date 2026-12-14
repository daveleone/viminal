//! Text objects: `iw aw iW aW i" a" i' a' i( a( i[ a[ i{ a{ ic ac io ao iu au`.

use crate::text::{Doc, LogicalLine, TextPos, char_class};
use crate::types::{GridPos, LineId};
use crate::zones;

/// The span selected by a text object.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum ObjRange {
    /// Charwise, both ends inclusive.
    Chars(TextPos, TextPos),
    /// Whole rows `first..=last` (expanded to logical lines when yanked).
    Lines(LineId, LineId),
}

/// Upper bound on characters scanned when matching brackets.
const BRACKET_SCAN_LIMIT: usize = 1_000_000;

/// Resolve text object `obj` (the char after `i`/`a`) at `cursor`.
pub(crate) fn select(
    doc: &Doc,
    cursor: GridPos,
    obj: char,
    around: bool,
    count: usize,
) -> Option<ObjRange> {
    match obj {
        'w' => word(doc, cursor, false, around, count),
        'W' => word(doc, cursor, true, around, count),
        '"' | '\'' | '`' => quote(doc, cursor, obj, around),
        '(' | ')' | 'b' => bracket(doc, cursor, '(', ')', around, count),
        '[' | ']' => bracket(doc, cursor, '[', ']', around, count),
        '{' | '}' | 'B' => bracket(doc, cursor, '{', '}', around, count),
        '<' | '>' => bracket(doc, cursor, '<', '>', around, count),
        // Both forms preserve the exact token for opening or copying.
        'u' => {
            let line = doc.line(cursor.line)?;
            let chars: Vec<_> = line
                .chars
                .iter()
                .copied()
                .zip(line.pos_map.iter().copied())
                .collect();
            let hint = crate::hints::builtin_matches(&chars)
                .filter(|h| h.end >= cursor)
                .nth(count.saturating_sub(1))?;
            Some(ObjRange::Chars(
                doc.pos_floor(hint.start)?,
                doc.pos_floor(hint.end)?,
            ))
        }
        'c' => command(doc, cursor, around),
        'o' => output(doc, cursor, around),
        _ => None,
    }
}

fn run_bounds(line: &LogicalLine, i: usize, big: bool) -> (usize, usize) {
    let c = char_class(line.chars[i], big);
    let mut s = i;
    while s > 0 && char_class(line.chars[s - 1], big) == c {
        s -= 1;
    }
    let mut e = i;
    while e + 1 < line.len() && char_class(line.chars[e + 1], big) == c {
        e += 1;
    }
    (s, e)
}

fn word(doc: &Doc, cursor: GridPos, big: bool, around: bool, count: usize) -> Option<ObjRange> {
    let line = doc.line(cursor.line)?;
    if line.is_empty() {
        return None;
    }
    let i = line.index_of(cursor).min(line.len() - 1);
    let blank = |j: usize| char_class(line.chars[j], big) == 0;
    let (mut s, mut e) = run_bounds(&line, i, big);
    let started_blank = blank(i);
    if around {
        if started_blank {
            // whitespace + following word
            if e + 1 < line.len() {
                e = run_bounds(&line, e + 1, big).1;
            }
        } else if e + 1 < line.len() && blank(e + 1) {
            e = run_bounds(&line, e + 1, big).1;
        } else if s > 0 && blank(s - 1) {
            s = run_bounds(&line, s - 1, big).0;
        }
    }
    for _ in 1..count {
        if e + 1 >= line.len() {
            break;
        }
        e = run_bounds(&line, e + 1, big).1;
        if around && e + 1 < line.len() && (blank(e) || blank(e + 1)) {
            // `aw` counts word + whitespace as one unit.
            e = run_bounds(&line, e + 1, big).1;
        }
    }
    Some(ObjRange::Chars(
        TextPos {
            first: line.first,
            idx: s,
        },
        TextPos {
            first: line.first,
            idx: e,
        },
    ))
}

fn quote(doc: &Doc, cursor: GridPos, q: char, around: bool) -> Option<ObjRange> {
    let line = doc.line(cursor.line)?;
    if line.is_empty() {
        return None;
    }
    let chars = &line.chars;
    let i = line.index_of(cursor).min(chars.len() - 1);
    let escaped = |j: usize| {
        let mut n = 0;
        let mut k = j;
        while k > 0 && chars[k - 1] == '\\' {
            n += 1;
            k -= 1;
        }
        n % 2 == 1
    };
    let quotes: Vec<usize> = (0..chars.len())
        .filter(|&j| chars[j] == q && !escaped(j))
        .collect();
    let (open, close) = if let Some(k) = quotes.iter().position(|&j| j == i) {
        if k % 2 == 0 {
            (quotes[k], *quotes.get(k + 1)?)
        } else {
            (quotes[k - 1], quotes[k])
        }
    } else {
        let before = quotes.iter().rev().find(|&&j| j < i).copied();
        let after = quotes.iter().find(|&&j| j > i).copied();
        match (before, after) {
            (Some(b), Some(a)) => (b, a),
            (None, Some(a)) => {
                let next = quotes.iter().find(|&&j| j > a).copied()?;
                (a, next)
            }
            _ => return None,
        }
    };
    let (s, e) = if around {
        let (mut s, mut e) = (open, close);
        let ws = |j: usize| chars[j] == ' ' || chars[j] == '\t';
        if e + 1 < chars.len() && ws(e + 1) {
            while e + 1 < chars.len() && ws(e + 1) {
                e += 1;
            }
        } else {
            while s > 0 && ws(s - 1) {
                s -= 1;
            }
        }
        (s, e)
    } else {
        if open + 1 > close.checked_sub(1)? {
            return None; // empty `""`
        }
        (open + 1, close - 1)
    };
    Some(ObjRange::Chars(
        TextPos {
            first: line.first,
            idx: s,
        },
        TextPos {
            first: line.first,
            idx: e,
        },
    ))
}

/// Find the unmatched `open` at or before `p` (scanning backwards).
fn find_open(
    doc: &Doc,
    from: TextPos,
    open: char,
    close: char,
    include_from: bool,
) -> Option<TextPos> {
    let mut depth = 0usize;
    let mut p = if include_from { from } else { doc.prev(from)? };
    for _ in 0..BRACKET_SCAN_LIMIT {
        match doc.char_at(p) {
            Some(c) if c == open => {
                if depth == 0 {
                    return Some(p);
                }
                depth -= 1;
            }
            Some(c) if c == close && p != from => depth += 1,
            _ => {}
        }
        p = doc.prev(p)?;
    }
    None
}

fn find_close(doc: &Doc, open_pos: TextPos, open: char, close: char) -> Option<TextPos> {
    let mut depth = 0usize;
    let mut p = doc.next(open_pos)?;
    for _ in 0..BRACKET_SCAN_LIMIT {
        match doc.char_at(p) {
            Some(c) if c == close => {
                if depth == 0 {
                    return Some(p);
                }
                depth -= 1;
            }
            Some(c) if c == open => depth += 1,
            _ => {}
        }
        p = doc.next(p)?;
    }
    None
}

fn bracket(
    doc: &Doc,
    cursor: GridPos,
    open: char,
    close: char,
    around: bool,
    count: usize,
) -> Option<ObjRange> {
    let cur = doc.pos_floor(cursor)?;
    let mut o = match doc.char_at(cur) {
        Some(c) if c == open => cur,
        Some(c) if c == close => find_open(doc, cur, open, close, false)?,
        _ => find_open(doc, cur, open, close, false)?,
    };
    let mut c = find_close(doc, o, open, close)?;
    for _ in 1..count.min(1000) {
        o = find_open(doc, o, open, close, false)?;
        c = find_close(doc, o, open, close)?;
    }
    if around {
        return Some(ObjRange::Chars(o, c));
    }
    let mut s = doc.next(o)?;
    let e = doc.prev(c)?;
    let open_at_eol = doc.char_at(s).is_none();
    if open_at_eol {
        // `{` ends its line: if `}` starts (after indentation) its own line,
        // the inner object is the lines in between (linewise, like Vim).
        let close_line = doc.line(doc.grid(c).line)?;
        let only_ws_before = close_line.chars[..c.idx]
            .iter()
            .all(|ch| ch.is_whitespace());
        if only_ws_before && c.first > o.first {
            let inner_first = doc.next(s)?;
            let prev = doc.prev_line(&close_line)?;
            if inner_first.first > prev.first {
                return None;
            }
            return Some(ObjRange::Lines(inner_first.first, prev.last));
        }
        s = doc.next(s)?;
    }
    if s > e {
        return None;
    }
    Some(ObjRange::Chars(s, e))
}

/// `ic` (command text) / `ac` (prompt + command text).
fn command(doc: &Doc, cursor: GridPos, around: bool) -> Option<ObjRange> {
    let src = doc.src;
    let zs = zones::sorted(src);
    let i = zones::containing(&zs, cursor.line)?;
    let z = zs[i];
    let start_g = if around {
        z.prompt_start
    } else {
        z.input_start?
    };
    let start_g = zones::clamp_pos(src, start_g)?;
    let start = doc.pos_ceil(start_g)?;
    let last_row = zones::command_last_row(src, &zs, i)?;
    // Scan back from the end of the last command row to its last non-blank.
    let last_line = doc.line(last_row)?;
    let mut end = TextPos {
        first: last_line.first,
        idx: last_line.len(),
    };
    loop {
        if end < start {
            return None;
        }
        if let Some(c) = doc.char_at(end)
            && !c.is_whitespace()
        {
            break;
        }
        end = doc.prev(end)?;
    }
    Some(ObjRange::Chars(start, end))
}

/// `io` (command output) / `ao` (whole zone: prompt, command and output).
fn output(doc: &Doc, cursor: GridPos, around: bool) -> Option<ObjRange> {
    let src = doc.src;
    let zs = zones::sorted(src);
    let i = zones::containing(&zs, cursor.line)?;
    let (out_first, out_last) = zones::output_rows(src, &zs, i)?;
    if around {
        let (b0, _) = doc.bounds()?;
        let first = zs[i].prompt_start.line.max(b0);
        Some(ObjRange::Lines(first, out_last))
    } else {
        Some(ObjRange::Lines(out_first, out_last))
    }
}
