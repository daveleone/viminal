//! Weighted pane layout, independent of PTYs and pixel dimensions.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct PaneId(pub u64);
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SplitAxis {
    /// Stacked top to bottom.
    Horizontal,
    /// Side by side.
    Vertical,
}
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FocusDir {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Debug)]
pub enum LayoutNode {
    Leaf(PaneId),
    Split {
        axis: SplitAxis,
        children: Vec<(f32, LayoutNode)>,
    },
}
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct PaneRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl PaneRect {
    const FULL: Self = Self {
        x: 0.,
        y: 0.,
        w: 1.,
        h: 1.,
    };

    /// Project onto the movement axis and its perpendicular.
    fn intervals(self, dir: FocusDir) -> (f32, f32, f32, f32) {
        match dir {
            FocusDir::Left | FocusDir::Right => (self.x, self.x + self.w, self.y, self.y + self.h),
            FocusDir::Up | FocusDir::Down => (self.y, self.y + self.h, self.x, self.x + self.w),
        }
    }
}

impl LayoutNode {
    fn contains(&self, target: PaneId) -> bool {
        match self {
            Self::Leaf(id) => *id == target,
            Self::Split { children, .. } => {
                children.iter().any(|(_, child)| child.contains(target))
            }
        }
    }

    fn split(&mut self, target: PaneId, axis: SplitAxis, new: PaneId) -> bool {
        match self {
            Self::Leaf(id) if *id == target => {
                *self = Self::Split {
                    axis,
                    children: vec![(1., Self::Leaf(target)), (1., Self::Leaf(new))],
                };
                true
            }
            Self::Leaf(_) => false,
            Self::Split {
                axis: current,
                children,
            } => {
                if *current == axis
                    && let Some(i) = children
                        .iter()
                        .position(|(_, node)| matches!(node,Self::Leaf(id) if *id==target))
                {
                    // Bisect only the target's share. Other siblings keep their sizes.
                    children[i].0 *= 0.5;
                    children.insert(i + 1, (children[i].0, Self::Leaf(new)));
                    true
                } else {
                    children
                        .iter_mut()
                        .any(|(_, child)| child.split(target, axis, new))
                }
            }
        }
    }

    fn remove(&mut self, target: PaneId) -> bool {
        let Self::Split { children, .. } = self else {
            return false;
        };
        if let Some(i) = children
            .iter()
            .position(|(_, node)| matches!(node,Self::Leaf(id) if *id==target))
        {
            let (weight, _) = children.remove(i);
            if children.len() == 1 {
                *self = children.remove(0).1;
            } else {
                let neighbor = i.min(children.len() - 1);
                children[neighbor].0 += weight;
            }
            true
        } else {
            children.iter_mut().any(|(_, child)| child.remove(target))
        }
    }

    fn resize(&mut self, target: PaneId, delta: f32) -> bool {
        let Self::Split { children, .. } = self else {
            return false;
        };
        let Some(i) = children
            .iter()
            .position(|(_, node)| matches!(node,Self::Leaf(id) if *id==target))
        else {
            return children
                .iter_mut()
                .any(|(_, node)| node.resize(target, delta));
        };
        let total: f32 = children.iter().map(|(weight, _)| weight).sum();
        let old = children[i].0 / total;
        let new = (old + delta).clamp(0.15, 0.85);
        if (new - old).abs() < f32::EPSILON {
            return false;
        }
        let scale = (1. - new) / (total - children[i].0);
        for (j, (weight, _)) in children.iter_mut().enumerate() {
            *weight = if i == j { new } else { *weight * scale };
        }
        true
    }

    fn equalize(&mut self) {
        if let Self::Split { children, .. } = self {
            for (weight, child) in children {
                *weight = 1.;
                child.equalize();
            }
        }
    }

    fn layout(&self, rect: PaneRect, out: &mut Vec<(PaneId, PaneRect)>) {
        match self {
            Self::Leaf(id) => out.push((*id, rect)),
            Self::Split { axis, children } => {
                let total: f32 = children.iter().map(|(weight, _)| weight).sum();
                let mut sum = 0.;
                let mut start = 0.;
                for (weight, child) in children {
                    sum += weight;
                    let end = sum / total;
                    let sub = match axis {
                        SplitAxis::Vertical => PaneRect {
                            x: rect.x + rect.w * start,
                            w: rect.w * (end - start),
                            ..rect
                        },
                        SplitAxis::Horizontal => PaneRect {
                            y: rect.y + rect.h * start,
                            h: rect.h * (end - start),
                            ..rect
                        },
                    };
                    child.layout(sub, out);
                    start = end;
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct PaneTree {
    root: LayoutNode,
    focused: PaneId,
    zoomed: bool,
    len: usize,
}

impl PaneTree {
    pub fn new(root_pane: PaneId) -> Self {
        Self {
            root: LayoutNode::Leaf(root_pane),
            focused: root_pane,
            zoomed: false,
            len: 1,
        }
    }
    pub fn root(&self) -> &LayoutNode {
        &self.root
    }
    /// After closing the last pane this retains its ID until the host drops the tree.
    pub fn focused(&self) -> PaneId {
        self.focused
    }
    pub fn zoomed(&self) -> Option<PaneId> {
        self.zoomed.then_some(self.focused)
    }
    pub fn set_focused(&mut self, id: PaneId) -> bool {
        if !self.root.contains(id) {
            return false;
        }
        if self.focused != id {
            self.zoomed = false;
        }
        self.focused = id;
        true
    }
    pub fn pane_ids(&self) -> Vec<PaneId> {
        let mut ids = Vec::with_capacity(self.len);
        fn visit(node: &LayoutNode, ids: &mut Vec<PaneId>) {
            match node {
                LayoutNode::Leaf(id) => ids.push(*id),
                LayoutNode::Split { children, .. } => {
                    for (_, child) in children {
                        visit(child, ids);
                    }
                }
            }
        }
        visit(&self.root, &mut ids);
        ids
    }
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn split(&mut self, target: PaneId, axis: SplitAxis, new_pane: PaneId) -> bool {
        if self.root.contains(new_pane) || !self.root.split(target, axis, new_pane) {
            return false;
        }
        self.len += 1;
        self.focused = new_pane;
        self.zoomed = false;
        true
    }

    pub fn close(&mut self, target: PaneId) -> Option<PaneId> {
        let ids = self.pane_ids();
        let index = ids.iter().position(|&id| id == target)?;
        self.len -= 1;
        if self.is_empty() {
            self.root = LayoutNode::Split {
                axis: SplitAxis::Horizontal,
                children: Vec::new(),
            };
            self.zoomed = false;
            return None;
        }
        self.root.remove(target);
        if target == self.focused {
            self.focused = ids
                .get(index + 1)
                .copied()
                .unwrap_or_else(|| ids[index - 1]);
            self.zoomed = false;
        }
        Some(self.focused)
    }

    pub fn toggle_zoom(&mut self) {
        if !self.is_empty() {
            self.zoomed = !self.zoomed;
        }
    }
    /// Change the focused leaf's share of its immediate split.
    pub fn resize_focused(&mut self, delta: f32) -> bool {
        delta.is_finite() && delta != 0. && self.root.resize(self.focused, delta)
    }

    pub fn equalize(&mut self) {
        self.root.equalize();
    }
    pub fn compute_rects(&self) -> Vec<(PaneId, PaneRect)> {
        if let Some(id) = self.zoomed() {
            return vec![(id, PaneRect::FULL)];
        }
        let mut out = Vec::with_capacity(self.len);
        self.root.layout(PaneRect::FULL, &mut out);
        out
    }

    pub fn focus_direction(&mut self, dir: FocusDir) -> Option<PaneId> {
        let rects = self.compute_rects();
        let (_, origin) = rects.iter().find(|(id, _)| *id == self.focused)?;
        let (a, b, c, d) = origin.intervals(dir);
        let (id, _, _) =
            rects
                .iter()
                .filter_map(|&(id, rect)| {
                    let (left, right, top, bottom) = rect.intervals(dir);
                    let gap = match dir {
                        FocusDir::Left | FocusDir::Up => a - right,
                        FocusDir::Right | FocusDir::Down => left - b,
                    };
                    let overlap = d.min(bottom) - c.max(top);
                    (id != self.focused && gap >= -f32::EPSILON && overlap > f32::EPSILON)
                        .then_some((id, gap.max(0.), overlap))
                })
                .min_by(|a, b| a.1.total_cmp(&b.1).then_with(|| b.2.total_cmp(&a.2)))?;
        self.focused = id;
        Some(id)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn resize_parent_only() {
        let mut tree = PaneTree::new(PaneId(1));
        assert!(!tree.resize_focused(0.1));
        tree.split(PaneId(1), SplitAxis::Vertical, PaneId(2));
        tree.split(PaneId(2), SplitAxis::Vertical, PaneId(3));
        assert!(!tree.resize_focused(f32::NAN));
        assert!(tree.resize_focused(0.15));
        let rects = tree.compute_rects();
        for ((_, r), w) in rects.iter().zip([0.4, 0.2, 0.4]) {
            assert!((r.w - w).abs() < 1e-6);
        }
        tree.split(PaneId(3), SplitAxis::Horizontal, PaneId(4));
        for (delta, h) in [(2., 0.85), (-3., 0.15)] {
            assert!(tree.resize_focused(delta));
            assert!(!tree.resize_focused(delta));
            let rects = tree.compute_rects();
            assert!((rects[3].1.w - 0.4).abs() < 1e-6);
            assert!((rects[3].1.h - h).abs() < 1e-6);
            assert!((rects[2].1.h + h - 1.).abs() < 1e-6);
        }
    }

    use super::{FocusDir::*, SplitAxis::*, *};
    const A: PaneId = PaneId(1);
    const B: PaneId = PaneId(2);
    const C: PaneId = PaneId(3);
    const D: PaneId = PaneId(4);
    fn nested() -> PaneTree {
        let mut t = PaneTree::new(A);
        assert!(t.split(A, Vertical, B));
        assert!(t.split(B, Horizontal, C));
        assert!(t.split(A, Horizontal, D));
        t
    }
    #[test]
    fn nested_navigation_and_edges() {
        let mut t = nested();
        assert_eq!(t.pane_ids(), [A, D, B, C]);
        assert_eq!(
            t.compute_rects()[3],
            (
                C,
                PaneRect {
                    x: 0.5,
                    y: 0.5,
                    w: 0.5,
                    h: 0.5
                }
            )
        );
        assert_eq!(t.focus_direction(Left), None);
        assert_eq!(t.focus_direction(Right), Some(C));
        assert_eq!(t.focus_direction(Up), Some(B));
        assert_eq!(t.focus_direction(Left), Some(A));
        assert_eq!(t.focus_direction(Down), Some(D));
        assert_eq!(t.focus_direction(Down), None);
    }
    #[test]
    fn nary_splits_equalize_recursively() {
        let mut t = PaneTree::new(A);
        t.split(A, Vertical, B);
        t.split(B, Vertical, C);
        assert!(matches!(t.root(),LayoutNode::Split{children,..} if children.len()==3));
        assert_eq!(
            t.compute_rects()
                .iter()
                .map(|(_, r)| r.w)
                .collect::<Vec<_>>(),
            [0.5, 0.25, 0.25]
        );
        t.split(A, Horizontal, D);
        t.split(A, Horizontal, PaneId(5));
        t.equalize();
        for (id, r) in t.compute_rects() {
            assert!((r.w - 1. / 3.).abs() < 1e-6);
            if id != B && id != C {
                assert!((r.h - 1. / 3.).abs() < 1e-6);
            }
        }
    }
    #[test]
    fn close_collapses_and_empties() {
        let mut t = nested();
        assert_eq!(t.close(B), Some(D));
        assert_eq!(t.close(C), Some(D));
        assert_eq!(t.close(D), Some(A));
        assert!(matches!(t.root(), LayoutNode::Leaf(A)));
        assert_eq!(t.close(A), None);
        assert!(t.is_empty());
        assert!(t.compute_rects().is_empty());
        assert!(t.pane_ids().is_empty());
    }
    #[test]
    fn zoom_preserves_layout_and_failed_operations() {
        let mut t = nested();
        let before = t.compute_rects();
        t.toggle_zoom();
        assert_eq!(t.compute_rects(), [(D, PaneRect::FULL)]);
        assert_eq!(t.focus_direction(Up), None);
        assert!(!t.split(A, Vertical, B));
        assert!(!t.split(PaneId(8), Horizontal, PaneId(9)));
        assert!(!t.set_focused(PaneId(8)));
        assert_eq!(t.close(PaneId(8)), None);
        assert_eq!(t.zoomed(), Some(D));
        assert_eq!(t.len(), 4);
        t.toggle_zoom();
        assert_eq!(t.compute_rects(), before);
        t.toggle_zoom();
        assert!(t.split(A, Vertical, PaneId(5)));
        assert_eq!(t.zoomed(), None);
        assert_eq!(t.focused(), PaneId(5));
    }
}
