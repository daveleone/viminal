//! `LineId`-keyed marks and the `<C-o>`/`<C-i>` jumplist, both auto-pruned on
//! scrollback eviction.

use std::collections::HashMap;

use crate::types::{GridPos, LineId};

const JUMPLIST_CAP: usize = 100;

/// Named marks (`m{a-z}`).
#[derive(Clone, Debug, Default)]
pub struct Marks {
    map: HashMap<char, GridPos>,
}

impl Marks {
    pub fn set(&mut self, name: char, pos: GridPos) {
        self.map.insert(name, pos);
    }

    pub fn get(&self, name: char) -> Option<GridPos> {
        self.map.get(&name).copied()
    }

    /// Drop marks on evicted rows.
    pub fn prune(&mut self, oldest: LineId) {
        self.map.retain(|_, p| p.line >= oldest);
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Vim-style jumplist.
#[derive(Clone, Debug, Default)]
pub struct JumpList {
    entries: Vec<GridPos>,
    /// Position in `entries`; `== entries.len()` when not navigating.
    idx: usize,
}

impl JumpList {
    /// Record `pos` before a jump.
    pub fn push(&mut self, pos: GridPos) {
        self.entries.retain(|p| p.line != pos.line);
        self.entries.push(pos);
        if self.entries.len() > JUMPLIST_CAP {
            let excess = self.entries.len() - JUMPLIST_CAP;
            self.entries.drain(..excess);
        }
        self.idx = self.entries.len();
    }

    /// `<C-o>`: go to an older position.
    pub fn back(&mut self, current: GridPos) -> Option<GridPos> {
        if self.idx >= self.entries.len() {
            // Remember where we are so `<C-i>` can come back.
            self.entries.retain(|p| p.line != current.line);
            self.entries.push(current);
            self.idx = self.entries.len() - 1;
        }
        if self.idx == 0 {
            return None;
        }
        self.idx -= 1;
        Some(self.entries[self.idx])
    }

    /// `<C-i>`: go to a newer position.
    pub fn forward(&mut self) -> Option<GridPos> {
        if self.idx + 1 < self.entries.len() {
            self.idx += 1;
            Some(self.entries[self.idx])
        } else {
            None
        }
    }

    /// Drop entries on evicted rows.
    pub fn prune(&mut self, oldest: LineId) {
        let before_idx = self.entries[..self.idx.min(self.entries.len())]
            .iter()
            .filter(|p| p.line < oldest)
            .count();
        self.entries.retain(|p| p.line >= oldest);
        self.idx = self.idx.saturating_sub(before_idx).min(self.entries.len());
    }

    pub fn entries(&self) -> &[GridPos] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(l: u64) -> GridPos {
        GridPos::new(LineId(l), 0)
    }

    #[test]
    fn back_and_forward() {
        let mut j = JumpList::default();
        j.push(p(1));
        j.push(p(5));
        assert_eq!(j.back(p(9)), Some(p(5)));
        assert_eq!(j.back(p(5)), Some(p(1)));
        assert_eq!(j.back(p(1)), None);
        assert_eq!(j.forward(), Some(p(5)));
        assert_eq!(j.forward(), Some(p(9)));
        assert_eq!(j.forward(), None);
    }

    #[test]
    fn prune_adjusts_index() {
        let mut j = JumpList::default();
        for l in [1, 2, 3, 4] {
            j.push(p(l));
        }
        j.prune(LineId(3));
        assert_eq!(j.entries(), &[p(3), p(4)]);
        assert_eq!(j.back(p(10)), Some(p(4)));
    }
}
