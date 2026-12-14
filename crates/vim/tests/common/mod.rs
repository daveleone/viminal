#![allow(dead_code)]

use vim::test_support::{FakeTextSource, keys};
use vim::{CellWidth, Effect, GridPos, Mode, TextSource, VimEngine};

/// Engine + fake grid test harness.
pub struct H {
    pub e: VimEngine,
    pub src: FakeTextSource,
    /// Effects produced by the last `feed`.
    pub fx: Vec<Effect>,
}

impl H {
    /// Engine in Terminal mode over `lines` (soft-wrapped at `cols`).
    pub fn new(cols: usize, lines: &[&str]) -> Self {
        Self {
            e: VimEngine::new(),
            src: FakeTextSource::from_lines(cols, lines),
            fx: Vec::new(),
        }
    }

    pub fn from_src(src: FakeTextSource) -> Self {
        Self {
            e: VimEngine::new(),
            src,
            fx: Vec::new(),
        }
    }

    /// Enter Normal mode with the live cursor at `pos`.
    pub fn normal_at(mut self, line: u64, col: usize) -> Self {
        self.src
            .set_live_cursor(GridPos::new(vim::LineId(line), col));
        self.fx = self.e.enter_normal(&self.src);
        assert_eq!(self.e.mode(), Mode::Normal);
        self
    }

    /// Feed keys in Vim notation; returns (and stores) all effects.
    pub fn feed(&mut self, notation: &str) -> Vec<Effect> {
        let mut all = Vec::new();
        for k in keys(notation) {
            all.extend(self.e.handle_key(k, &self.src, false));
            assert_invariants(&self.e, &self.src);
        }
        self.fx = all.clone();
        all
    }

    pub fn cursor(&self) -> (u64, usize) {
        let c = self.e.cursor();
        (c.line.0, c.col)
    }

    /// The last `Yank` effect of the last `feed`.
    pub fn yanked(&self) -> Option<(char, String, bool)> {
        self.fx.iter().rev().find_map(|f| match f {
            Effect::Yank {
                register,
                text,
                linewise,
            } => Some((*register, text.clone(), *linewise)),
            _ => None,
        })
    }

    /// Text of the last yank (panics if none).
    pub fn yank_text(&self) -> String {
        self.yanked().expect("expected a Yank effect").1
    }

    pub fn has(&self, f: &Effect) -> bool {
        self.fx.contains(f)
    }

    pub fn bell(&self) -> bool {
        self.has(&Effect::Bell)
    }
}

/// Spec §6 invariants, asserted after every key.
pub fn assert_invariants(e: &VimEngine, src: &dyn TextSource) {
    let Some(b) = src.line_bounds() else { return };
    if e.mode() == Mode::Terminal {
        return;
    }
    let c = e.cursor();
    assert!(b.contains(&c.line), "cursor {c:?} outside bounds {b:?}");
    if let Some(cell) = src.cell(c) {
        assert!(
            !matches!(
                cell.width,
                CellWidth::WideSpacer | CellWidth::LeadingWideCharSpacer
            ),
            "cursor {c:?} on a spacer cell"
        );
    }
    if let Some(sel) = e.selection() {
        assert!(
            b.contains(&sel.anchor.line),
            "visual anchor {:?} outside bounds {b:?}",
            sel.anchor
        );
    }
}
