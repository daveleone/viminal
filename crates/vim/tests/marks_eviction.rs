//! Marks, jumplist, scrollback-eviction reconciliation and a deterministic
//! random-key fuzz pass asserting the spec §6 invariants.

mod common;

use common::{H, assert_invariants};
use vim::test_support::{FakeTextSource, gp, keys};
use vim::{Effect, GridPos, LineId, Mode, SemanticZone, VimEngine};

fn numbered(n: usize) -> H {
    let lines: Vec<String> = (0..n).map(|i| format!("  line {i} text")).collect();
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    H::new(40, &refs)
}

#[test]
fn marks_linewise_and_exact() {
    let mut h = numbered(20).normal_at(3, 7);
    h.feed("ma");
    h.feed("G");
    h.feed("'a");
    assert_eq!(h.cursor(), (3, 2), "' goes to first non-blank");
    h.feed("G`a");
    assert_eq!(h.cursor(), (3, 7), "` goes to the exact position");
    assert_eq!(h.e.mark('a'), Some(gp(3, 7)));
    h.feed("'z");
    assert!(h.bell(), "unset mark");
}

#[test]
fn mark_motions_under_operator() {
    let mut h = numbered(20).normal_at(3, 7);
    h.feed("majj");
    h.feed("y'a");
    assert_eq!(h.yanked().unwrap().1.lines().count(), 3);
    assert!(h.yanked().unwrap().2, "' is linewise");
    assert_eq!(h.cursor().0, 3);
    h.feed("jjy`a");
    assert_eq!(
        h.yank_text(),
        "3 text\n  line 4 text\n  line ",
        "` is exclusive"
    );
}

#[test]
fn backtick_backtick_returns_from_jump() {
    let mut h = numbered(20).normal_at(4, 5);
    h.feed("G");
    h.feed("``");
    assert_eq!(h.cursor(), (4, 5));
    h.feed("''");
    assert_eq!(h.cursor(), (19, 2));
}

#[test]
fn jumplist_navigation() {
    let mut h = numbered(30).normal_at(10, 2);
    h.feed("G");
    assert_eq!(h.cursor().0, 29);
    h.feed("gg");
    assert_eq!(h.cursor().0, 0);
    h.feed("<C-o>");
    assert_eq!(h.cursor().0, 29);
    h.feed("<C-o>");
    assert_eq!(h.cursor().0, 10);
    h.feed("<C-o>");
    assert!(h.bell());
    h.feed("<C-i>");
    assert_eq!(h.cursor().0, 29);
    h.feed("<Tab>");
    assert_eq!(h.cursor().0, 0);
    h.feed("<C-i>");
    assert!(h.bell());
    // plain motions are not jumps
    let mut h = numbered(30).normal_at(10, 2);
    h.feed("5j<C-o>");
    assert!(h.bell());
}

#[test]
fn eviction_clamps_cursor_marks_and_jumps() {
    let mut h = numbered(30).normal_at(2, 4);
    h.feed("ma");
    h.feed("20Gmb");
    h.feed("5G"); // jumplist: row 2, row 19
    h.src.evict(10);
    h.e.reconcile_eviction(&h.src);
    assert_eq!(h.e.cursor(), GridPos::new(LineId(10), 0));
    assert!(h.e.clamped_to_oldest());
    assert_eq!(h.e.mark('a'), None, "mark on evicted row pruned");
    assert_eq!(h.e.mark('b'), Some(gp(19, 2)));
    assert!(h.e.jumplist().entries().iter().all(|p| p.line.0 >= 10));
    h.feed("'a");
    assert!(h.bell());
    h.feed("<C-o>");
    assert_eq!(h.cursor().0, 19);
    h.feed("j");
    assert!(!h.e.clamped_to_oldest());
}

#[test]
fn eviction_clamps_visual_anchor() {
    let mut h = numbered(30).normal_at(3, 4);
    h.feed("vjj");
    h.src.evict(4);
    let fx = h.feed("l");
    let sel = h.e.selection().unwrap();
    assert_eq!(sel.anchor, gp(4, 0));
    assert!(h.e.clamped_to_oldest());
    assert!(
        fx.iter()
            .any(|f| matches!(f, Effect::SetSelection(Some(_))))
    );
    h.feed("y");
    assert!(h.yanked().is_some());
}

#[test]
fn eviction_of_everything_is_safe() {
    let mut h = numbered(5).normal_at(4, 0);
    h.src.evict(5);
    for k in keys("jkG/x<CR>yyvy<C-o>") {
        let fx = h.e.handle_key(k, &h.src, false);
        assert!(fx.contains(&Effect::Bell) || fx.is_empty() || h.e.mode() != Mode::Terminal);
    }
    h.src.push_line("fresh");
    h.feed("gg");
    assert_eq!(h.cursor(), (5, 0));
}

#[test]
fn streaming_output_while_detached_keeps_cursor() {
    let mut h = numbered(10).normal_at(3, 3);
    for i in 0..50 {
        h.src.push_line(&format!("new {i}"));
    }
    h.feed("l");
    assert_eq!(h.cursor(), (3, 4), "cursor pinned to its LineId");
}

// ---------------------------------------------------------------------------
// Deterministic fuzzing (spec §6): random grids, wide/wrapped lines, eviction
// ticks and random key sequences. Invariants are asserted after every key by
// `assert_invariants`.
// ---------------------------------------------------------------------------

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len())]
    }
}

const ALPHABET: &[char] = &[
    'a', 'b', 'x', ' ', ' ', '(', ')', '"', '\'', '.', '/', '_', '中', '🎉', 'é', '{', '}', '-',
];

const KEYS: &[&str] = &[
    "h",
    "j",
    "k",
    "l",
    "w",
    "W",
    "b",
    "B",
    "e",
    "E",
    "ge",
    "gE",
    "0",
    "^",
    "$",
    "g_",
    "gg",
    "G",
    "H",
    "M",
    "L",
    "fa",
    "Fx",
    "t(",
    "T)",
    ";",
    ",",
    "<C-u>",
    "<C-d>",
    "<C-f>",
    "<C-b>",
    "<C-e>",
    "<C-y>",
    "[[",
    "]]",
    "[o",
    "]o",
    "[e",
    "]e",
    "gi",
    "yy",
    "yw",
    "ye",
    "y$",
    "yiw",
    "yaW",
    "yi\"",
    "ya(",
    "yi{",
    "yic",
    "yao",
    "yio",
    "v",
    "V",
    "<C-v>",
    "o",
    "O",
    "y",
    "Y",
    "viw",
    "vio",
    "\"a",
    "\"A",
    "2",
    "3",
    "0",
    "9",
    "ma",
    "'a",
    "`a",
    "''",
    "<C-o>",
    "<C-i>",
    "/a<CR>",
    "?x<CR>",
    "n",
    "N",
    "*",
    "#",
    "<Esc>",
    "gp",
    "gP",
    "<C-w>s",
    "<CR>",
    "+",
    "-",
    ":3<CR>",
    "gv",
    "gx",
    "i",
    "<C-\\><C-n>",
    "x",
    "d",
];

fn random_source(rng: &mut Lcg) -> FakeTextSource {
    let cols = 2 + rng.below(30);
    let mut src = FakeTextSource::new(cols);
    let n = 1 + rng.below(30);
    for _ in 0..n {
        let len = rng.below(70);
        let s: String = (0..len).map(|_| *rng.pick(ALPHABET)).collect();
        src.push_line(&s);
    }
    add_random_zones(rng, &mut src);
    src
}

fn add_random_zones(rng: &mut Lcg, src: &mut FakeTextSource) {
    let rows = src.next_id().0;
    let nz = rng.below(5);
    for id in 0..nz as u64 {
        let a = rng.below(rows as usize + 3) as u64;
        let r = |rng: &mut Lcg| rng.below(rows as usize + 3) as u64;
        let zone = SemanticZone {
            id,
            prompt_start: gp(a, rng.below(5)),
            input_start: (rng.below(3) > 0).then(|| gp(a, rng.below(8))),
            output_start: (rng.below(3) > 0).then(|| LineId(r(rng))),
            end: (rng.below(2) > 0).then(|| (LineId(r(rng)), rng.below(3) as i32)),
        };
        src.add_zone(zone);
    }
}

#[test]
fn fuzz_random_keys_preserve_invariants() {
    let mut rng = Lcg(0x5eed_1234_abcd_0001);
    for _round in 0..300 {
        let mut src = random_source(&mut rng);
        let rows = src.next_id().0 as usize;
        src.set_live_cursor(gp(rng.below(rows + 2) as u64, rng.below(40)));
        let mut e = VimEngine::new();
        e.enter_normal(&src);
        if rng.below(2) == 0 {
            e.set_viewport(LineId(rng.below(rows) as u64), 1 + rng.below(20));
        }
        for _ in 0..120 {
            match rng.below(40) {
                0 => {
                    let n = rng.below(4);
                    src.evict(n);
                }
                1 => {
                    let len = rng.below(50);
                    let s: String = (0..len).map(|_| *rng.pick(ALPHABET)).collect();
                    src.push_line(&s);
                }
                _ => {}
            }
            let seq = *rng.pick(KEYS);
            for k in keys(seq) {
                let _ = e.handle_key(k, &src, rng.below(5) == 0);
                assert_invariants(&e, &src);
            }
            if e.mode() == Mode::Terminal && rng.below(3) == 0 {
                e.enter_normal(&src);
            }
            if let Some(sel) = e.selection() {
                let _ = e.extract_selection_text(&src, &sel);
            }
        }
    }
}
