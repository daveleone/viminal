use crate::{PaneId, PaneTree};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct TabId(pub u64);

#[derive(Clone, Debug)]
pub struct Tab {
    pub id: TabId,
    pub title: String,
    pub tree: PaneTree,
}

/// Active-tab access and cycling require at least one open tab.
#[derive(Debug)]
pub struct TabManager {
    tabs: Vec<Tab>,
    active: usize,
}

impl TabManager {
    pub fn new(first_tab: TabId, first_pane: PaneId, title: impl Into<String>) -> Self {
        let mut manager = Self {
            tabs: Vec::new(),
            active: 0,
        };
        manager.new_tab(first_tab, first_pane, title);
        manager
    }
    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }
    pub fn active_index(&self) -> usize {
        self.active
    }
    pub fn active_tab(&self) -> &Tab {
        &self.tabs[self.active]
    }
    pub fn active_tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }
    pub fn new_tab(
        &mut self,
        tab_id: TabId,
        pane_id: PaneId,
        title: impl Into<String>,
    ) -> &mut Tab {
        self.active = self.tabs.len();
        self.tabs.push(Tab {
            id: tab_id,
            title: title.into(),
            tree: PaneTree::new(pane_id),
        });
        self.active_tab_mut()
    }
    /// Prefer the right neighbor on close. Unknown ids leave focus unchanged.
    pub fn close_tab(&mut self, id: TabId) -> Option<TabId> {
        if let Some(index) = self.tabs.iter().position(|tab| tab.id == id) {
            self.tabs.remove(index);
            if index < self.active || self.active == self.len() {
                self.active = self.active.saturating_sub(1);
            }
        }
        self.tabs.get(self.active).map(|tab| tab.id)
    }
    pub fn select_index(&mut self, idx: usize) -> bool {
        if idx >= self.len() {
            return false;
        }
        self.active = idx;
        true
    }
    pub fn next_tab(&mut self) -> TabId {
        self.active = (self.active + 1) % self.len();
        self.active_tab().id
    }
    pub fn prev_tab(&mut self) -> TabId {
        self.active = self.active.checked_sub(1).unwrap_or_else(|| self.len() - 1);
        self.active_tab().id
    }
    pub fn set_title(&mut self, id: TabId, title: impl Into<String>) {
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) {
            tab.title = title.into();
        }
    }
    pub fn len(&self) -> usize {
        self.tabs.len()
    }
    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn navigation_and_titles() {
        let mut m = TabManager::new(TabId(1), PaneId(11), "a");
        assert_eq!(m.next_tab(), TabId(1));
        assert_eq!(m.active_tab().tree.focused(), PaneId(11));
        m.new_tab(TabId(2), PaneId(22), "b");
        assert_eq!(m.active_index(), 1);
        assert_eq!(m.next_tab(), TabId(1));
        assert_eq!(m.prev_tab(), TabId(2));
        assert!(m.select_index(0));
        assert!(!m.select_index(2));
        m.set_title(TabId(1), "renamed");
        assert_eq!(m.active_tab().title, "renamed");
    }
    #[test]
    fn close_preserves_focus_and_allows_reopening() {
        let mut m = TabManager::new(TabId(1), PaneId(1), "a");
        for i in 2..=4 {
            m.new_tab(TabId(i), PaneId(i), "");
        }
        m.select_index(1);
        assert_eq!(m.close_tab(TabId(2)), Some(TabId(3)));
        assert_eq!(m.close_tab(TabId(1)), Some(TabId(3)));
        assert_eq!(m.active_index(), 0);
        assert_eq!(m.close_tab(TabId(99)), Some(TabId(3)));
        m.next_tab();
        assert_eq!(m.close_tab(TabId(4)), Some(TabId(3)));
        assert_eq!(m.close_tab(TabId(3)), None);
        assert!(m.is_empty());
        m.new_tab(TabId(5), PaneId(5), "");
        assert_eq!(m.active_tab().id, TabId(5));
    }
}
