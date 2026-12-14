//! Literal, smartcase search across soft-wrapped logical lines.

use std::ops::RangeInclusive;

use crate::text::{Doc, LogicalLine, TextPos};
use crate::types::{GridPos, LineId, TextSource};

/// A compiled smartcase query.
pub(crate) struct Query {
    needle: Vec<char>,
    ignore_case: bool,
}

#[inline]
fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

impl Query {
    /// Smartcase: case-insensitive unless the query contains an uppercase char.
    pub fn new(q: &str) -> Option<Self> {
        if q.is_empty() {
            return None;
        }
        let ignore_case = !q.chars().any(char::is_uppercase);
        let needle = q
            .chars()
            .map(|c| if ignore_case { fold(c) } else { c })
            .collect();
        Some(Self {
            needle,
            ignore_case,
        })
    }

    pub fn len(&self) -> usize {
        self.needle.len()
    }

    fn matches_at(&self, hay: &[char], i: usize) -> bool {
        if i + self.needle.len() > hay.len() {
            return false;
        }
        self.needle.iter().zip(&hay[i..]).all(|(n, h)| {
            let h = if self.ignore_case { fold(*h) } else { *h };
            *n == h
        })
    }

    /// All match start indices in a logical line.
    pub fn find_all(&self, line: &LogicalLine) -> Vec<usize> {
        let n = self.needle.len();
        if line.len() < n {
            return Vec::new();
        }
        (0..=line.len() - n)
            .filter(|&i| self.matches_at(&line.chars, i))
            .collect()
    }
}

/// Outcome of a directional search.
pub(crate) struct Hit {
    pub pos: TextPos,
    pub wrapped: bool,
}

/// Find the next match strictly after (or before, when `backward`) `from`.
pub(crate) fn find(
    doc: &Doc,
    from: TextPos,
    q: &Query,
    backward: bool,
    wrapscan: bool,
) -> Option<Hit> {
    let (start, end) = doc.bounds()?;
    let origin = doc.line(from.first)?;
    // Number of physical rows bounds the number of logical lines visited.
    let max_lines = (end.0 - start.0) as usize + 2;
    let mut line = origin.clone();
    let mut wrapped = false;
    for step in 0..=max_lines {
        let hits = q.find_all(&line);
        let pick = if step == 0 {
            if backward {
                hits.into_iter().rev().find(|&i| i < from.idx)
            } else {
                hits.into_iter().find(|&i| i > from.idx)
            }
        } else if line.first == origin.first {
            // Wrapped all the way around to the origin line.
            if backward {
                hits.into_iter().rev().find(|&i| i >= from.idx)
            } else {
                hits.into_iter().find(|&i| i <= from.idx)
            }
        } else if backward {
            hits.into_iter().next_back()
        } else {
            hits.into_iter().next()
        };
        if let Some(idx) = pick {
            return Some(Hit {
                pos: TextPos {
                    first: line.first,
                    idx,
                },
                wrapped,
            });
        }
        if step > 0 && line.first == origin.first {
            return None;
        }
        let next = if backward {
            doc.prev_line(&line)
        } else {
            doc.next_line(&line)
        };
        line = match next {
            Some(l) => l,
            None => {
                if !wrapscan {
                    return None;
                }
                wrapped = true;
                if backward {
                    doc.line(end)?
                } else {
                    doc.line(start)?
                }
            }
        };
    }
    None
}

/// All matches of `query` (smartcase, literal) on logical lines intersecting
/// `rows`, as inclusive `(start, end)` cell ranges — for match highlighting.
pub fn find_matches(
    source: &dyn TextSource,
    query: &str,
    rows: RangeInclusive<LineId>,
) -> Vec<(GridPos, GridPos)> {
    let Some(q) = Query::new(query) else {
        return Vec::new();
    };
    let doc = Doc::new(source);
    let Some((b0, b1)) = doc.bounds() else {
        return Vec::new();
    };
    let first_row = (*rows.start()).max(b0);
    let last_row = (*rows.end()).min(b1);
    let mut out = Vec::new();
    if first_row > last_row {
        return out;
    }
    let Some(mut line) = doc.line(first_row) else {
        return out;
    };
    loop {
        for i in q.find_all(&line) {
            out.push((line.grid(i), line.grid(i + q.len() - 1)));
        }
        if line.last >= last_row {
            break;
        }
        match doc.next_line(&line) {
            Some(n) => line = n,
            None => break,
        }
    }
    out
}
