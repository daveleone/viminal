//! Pure motion primitives over the logical character stream.

use crate::text::{BLANK, Doc, EMPTY, LogicalLine, TextPos};

/// How a motion's span is interpreted by an operator.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum MotionKind {
    Exclusive,
    Inclusive,
    Linewise,
}

/// `f`, `F`, `t`, `T`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum FindKind {
    Forward,
    Backward,
    TillForward,
    TillBackward,
}

impl FindKind {
    pub fn reversed(self) -> Self {
        match self {
            FindKind::Forward => FindKind::Backward,
            FindKind::Backward => FindKind::Forward,
            FindKind::TillForward => FindKind::TillBackward,
            FindKind::TillBackward => FindKind::TillForward,
        }
    }

    /// Vim: `f`/`t` are inclusive, `F`/`T` exclusive.
    pub fn kind(self) -> MotionKind {
        match self {
            FindKind::Forward | FindKind::TillForward => MotionKind::Inclusive,
            FindKind::Backward | FindKind::TillBackward => MotionKind::Exclusive,
        }
    }
}

#[inline]
fn is_space(c: u8) -> bool {
    c == BLANK || c == EMPTY
}

/// `w` / `W`: start of the next word; stops on empty lines.
pub(crate) fn word_fwd(doc: &Doc, start: TextPos, big: bool) -> TextPos {
    let mut p = start;
    let sc = doc.cls(p, big);
    if !is_space(sc) {
        loop {
            match doc.next(p) {
                Some(n) => {
                    p = n;
                    if doc.cls(p, big) != sc {
                        break;
                    }
                }
                None => return p,
            }
        }
    } else {
        match doc.next(p) {
            Some(n) => p = n,
            None => return p,
        }
    }
    loop {
        let c = doc.cls(p, big);
        if c == EMPTY || !is_space(c) {
            return p;
        }
        match doc.next(p) {
            Some(n) => p = n,
            None => return p,
        }
    }
}

/// `e` / `E`: end of the current/next word.
pub(crate) fn word_end(doc: &Doc, start: TextPos, big: bool) -> TextPos {
    let Some(mut p) = doc.next(start) else {
        return start;
    };
    while is_space(doc.cls(p, big)) {
        match doc.next(p) {
            Some(n) => p = n,
            None => return p,
        }
    }
    let c = doc.cls(p, big);
    while let Some(n) = doc.next(p) {
        if doc.cls(n, big) != c {
            break;
        }
        p = n;
    }
    p
}

/// `b` / `B`: start of the current/previous word; stops on empty lines.
pub(crate) fn word_back(doc: &Doc, start: TextPos, big: bool) -> TextPos {
    let Some(mut p) = doc.prev(start) else {
        return start;
    };
    loop {
        let c = doc.cls(p, big);
        if c == EMPTY {
            return p;
        }
        if c != BLANK {
            break;
        }
        match doc.prev(p) {
            Some(q) => p = q,
            None => return p,
        }
    }
    let c = doc.cls(p, big);
    while let Some(q) = doc.prev(p) {
        if doc.cls(q, big) != c {
            break;
        }
        p = q;
    }
    p
}

/// `ge` / `gE`: end of the previous word; stops on empty lines.
pub(crate) fn word_end_back(doc: &Doc, start: TextPos, big: bool) -> TextPos {
    let sc = doc.cls(start, big);
    let Some(mut p) = doc.prev(start) else {
        return start;
    };
    if !is_space(sc) {
        while doc.cls(p, big) == sc {
            match doc.prev(p) {
                Some(q) => p = q,
                None => return p,
            }
        }
    }
    loop {
        let c = doc.cls(p, big);
        if c == EMPTY || !is_space(c) {
            return p;
        }
        match doc.prev(p) {
            Some(q) => p = q,
            None => return p,
        }
    }
}

/// `f`/`F`/`t`/`T` within a logical line. `repeat` enables the `;`/`,`
/// rule that `t`/`T` skip an adjacent match.
pub(crate) fn find_char(
    line: &LogicalLine,
    idx: usize,
    kind: FindKind,
    ch: char,
    count: usize,
    repeat: bool,
) -> Option<usize> {
    let chars = &line.chars;
    let len = chars.len();
    match kind {
        FindKind::Forward | FindKind::TillForward => {
            let till = kind == FindKind::TillForward;
            let mut i = idx;
            if till && repeat && idx + 1 < len && chars[idx + 1] == ch {
                i = idx + 1;
            }
            for _ in 0..count {
                i = (i + 1..len).find(|&j| chars[j] == ch)?;
            }
            Some(if till { i - 1 } else { i })
        }
        FindKind::Backward | FindKind::TillBackward => {
            let till = kind == FindKind::TillBackward;
            let mut i = idx.min(len);
            if till && repeat && idx >= 1 && idx - 1 < len && chars[idx - 1] == ch {
                i = idx - 1;
            }
            for _ in 0..count {
                i = (0..i).rev().find(|&j| chars[j] == ch)?;
            }
            Some(if till { i + 1 } else { i })
        }
    }
}
