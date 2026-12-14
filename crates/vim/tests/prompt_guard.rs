//! Live-prompt ergonomics: Normal mode never walks into the blank screen rows
//! below the content, and backward horizontal motions on the live prompt row
//! stop at the `OSC 133;B` input start instead of the prompt path.

mod common;

use common::H;
use vim::test_support::{FakeTextSource, gp};
use vim::{Effect, LineId, Mode, SemanticZone};

const PROMPT: &str = r"PS C:\Users\leone\Downloads\viminal> ";

fn zone(id: u64, a: u64, b: (u64, usize), c: Option<u64>, d: Option<u64>) -> SemanticZone {
    SemanticZone {
        id,
        prompt_start: gp(a, 0),
        input_start: Some(gp(b.0, b.1)),
        output_start: c.map(LineId),
        end: d.map(|l| (LineId(l), 0)),
    }
}

/// Column where the command input starts on the live prompt row.
fn p() -> usize {
    PROMPT.len()
}

/// row 0 `PS C:\> dir`  (finished zone)
/// row 1 `a.txt`, row 2 blank (between outputs), row 3 `b.txt`
/// row 4 live prompt `PS C:\Users\...\viminal> echo hi`
/// rows 5..=9 blank screen rows below the prompt
fn shell() -> H {
    let live = format!("{PROMPT}echo hi");
    let mut src = FakeTextSource::from_lines(
        80,
        &[
            r"PS C:\> dir",
            "a.txt",
            "",
            "b.txt",
            &live,
            "",
            "",
            "",
            "",
            "",
        ],
    );
    src.add_zone(zone(0, 0, (0, 8), Some(1), Some(4)));
    src.add_zone(zone(1, 4, (4, p()), None, None));
    src.set_live_cursor(gp(4, live.len()));
    H::from_src(src)
}

fn at_prompt() -> H {
    let mut h = shell();
    h.e.enter_normal(&h.src);
    assert_eq!(h.cursor(), (4, p() + 6), "normalized onto the last char");
    h
}

// ---------------------------------------------------------------------------
// Trailing blank rows
// ---------------------------------------------------------------------------

#[test]
fn j_stops_at_the_prompt_row() {
    let mut h = at_prompt();
    h.feed("j");
    assert!(h.bell());
    assert_eq!(h.cursor().0, 4);
    h.feed("gj");
    assert_eq!(h.cursor().0, 4);
    h.feed("ggj");
    assert_eq!(h.cursor(), (1, 0));
    h.feed("j");
    assert_eq!(
        h.cursor(),
        (2, 0),
        "blank rows between outputs stay reachable"
    );
    h.feed("99j");
    assert_eq!(h.cursor().0, 4, "count clamps to the prompt row");
}

#[test]
fn page_motions_stop_at_the_prompt_row() {
    let mut h = at_prompt();
    h.e.set_viewport(LineId(0), 10);
    h.feed("gg<C-d>");
    assert_eq!(h.cursor().0, 4, "<C-d> clamps to the last content row");
    h.feed("gg<C-f>");
    assert_eq!(h.cursor().0, 4, "<C-f> clamps to the last content row");
}

#[test]
fn screen_bottom_and_line_motions_stop_at_the_prompt_row() {
    let mut h = at_prompt();
    h.e.set_viewport(LineId(0), 10);
    h.feed("ggL");
    assert_eq!(h.cursor().0, 4);
    h.feed("M");
    assert_eq!(h.cursor().0, 2, "M is the middle of the content");
    h.feed("gg9+");
    assert_eq!(h.cursor().0, 4);
    h.feed("+");
    assert!(h.bell());
    h.feed("<CR>");
    assert_eq!(h.cursor().0, 4);
}

#[test]
fn word_motions_stop_at_the_prompt_row() {
    let mut h = at_prompt();
    h.feed("w");
    assert!(h.bell(), "already on the last char");
    assert_eq!(h.cursor(), (4, p() + 6));
    h.feed("b");
    assert_eq!(h.cursor(), (4, p() + 5));
    h.feed("w");
    assert_eq!(
        h.cursor(),
        (4, p() + 6),
        "w lands on the last char, not below"
    );
    h.feed("b9w");
    assert_eq!(h.cursor().0, 4);
    h.feed("e");
    assert!(h.bell());
    assert_eq!(h.cursor().0, 4);
}

// ---------------------------------------------------------------------------
// Prompt-prefix guard
// ---------------------------------------------------------------------------

#[test]
fn backward_word_motions_stop_at_input_start() {
    let mut h = at_prompt();
    h.feed("b");
    assert_eq!(h.cursor(), (4, p() + 5));
    h.feed("b");
    assert_eq!(h.cursor(), (4, p()));
    h.feed("b");
    assert!(h.bell(), "never walks onto the prompt path");
    assert_eq!(h.cursor(), (4, p()));
    h.feed("$9B");
    assert_eq!(h.cursor(), (4, p()));
    h.feed("$9ge");
    assert_eq!(h.cursor(), (4, p()));
    h.feed("gE");
    assert!(h.bell());
}

#[test]
fn line_start_motions_stop_at_input_start() {
    let mut h = at_prompt();
    h.feed("0");
    assert_eq!(h.cursor(), (4, p()));
    h.feed("$^");
    assert_eq!(h.cursor(), (4, p()));
    h.feed("$<Home>");
    assert_eq!(h.cursor(), (4, p()));
}

#[test]
fn h_stops_at_input_start() {
    let mut h = at_prompt();
    h.feed("99h");
    assert_eq!(h.cursor(), (4, p()));
    h.feed("h");
    assert!(h.bell());
    assert_eq!(h.cursor(), (4, p()));
}

#[test]
fn backward_find_does_not_match_in_the_prompt() {
    let mut h = at_prompt();
    h.feed("F:");
    assert!(h.bell());
    assert_eq!(h.cursor(), (4, p() + 6));
    h.feed("Fe");
    assert_eq!(h.cursor(), (4, p()));
    h.feed("$Tv");
    assert!(h.bell(), "`v` only occurs in the prompt path");
}

#[test]
fn g0_crosses_into_the_prompt_and_frees_motions() {
    let mut h = at_prompt();
    h.feed("g0");
    assert_eq!(h.cursor(), (4, 0));
    h.feed("w");
    assert_eq!(h.cursor(), (4, 3));
    h.feed("b");
    assert_eq!(
        h.cursor(),
        (4, 0),
        "left of the input start nothing is clamped"
    );
    h.feed("$y0");
    assert_eq!(
        h.yank_text(),
        "echo h",
        "y0 from the input stops at input start"
    );
    h.feed("g0y$");
    assert_eq!(h.yank_text(), format!("{PROMPT}echo hi"));
}

#[test]
fn yank_backward_on_the_prompt_stops_at_input_start() {
    let mut h = at_prompt();
    h.feed("hyb");
    assert_eq!(h.yank_text(), "echo ");
    assert_eq!(h.cursor(), (4, p()));
}

#[test]
fn rows_above_the_prompt_are_unrestricted() {
    let mut h = at_prompt();
    h.feed("gg$0");
    assert_eq!(h.cursor(), (0, 0));
    h.feed("$b");
    assert_eq!(h.cursor(), (0, 8));
    h.feed("bb");
    assert_eq!(h.cursor(), (0, 3), "finished prompts are not guarded");
}

#[test]
fn empty_input_guards_the_prompt_char() {
    let mut src = FakeTextSource::from_lines(40, &["out", r"PS C:\> ", "", ""]);
    src.add_zone(zone(0, 1, (1, 8), None, None));
    src.set_live_cursor(gp(1, 8));
    let mut h = H::from_src(src);
    h.e.enter_normal(&h.src);
    assert_eq!(h.cursor(), (1, 6));
    h.feed("b");
    assert!(h.bell());
    h.feed("0");
    assert_eq!(h.cursor(), (1, 6));
    h.feed("g0");
    assert_eq!(h.cursor(), (1, 0));
    h.feed("j");
    assert!(h.bell());
    h.feed("k");
    assert_eq!(h.cursor(), (0, 0));
}

// ---------------------------------------------------------------------------
// enter_normal_above_prompt
// ---------------------------------------------------------------------------

#[test]
fn enter_normal_above_prompt_lands_on_the_row_above() {
    let mut h = shell();
    let fx = h.e.enter_normal_above_prompt(&h.src);
    assert_eq!(h.e.mode(), Mode::Normal);
    assert!(fx.contains(&Effect::EnterMode(Mode::Normal)));
    assert_eq!(h.cursor(), (3, 4), "column clamps onto `b.txt`");
    assert!(fx.contains(&Effect::MoveCursor(gp(3, 4))));
    h.feed("j");
    assert_eq!(h.cursor().0, 4);
}

#[test]
fn enter_normal_above_prompt_clamps_on_the_first_row() {
    let mut src = FakeTextSource::from_lines(40, &["$ ls"]);
    src.set_live_cursor(gp(0, 2));
    let mut h = H::from_src(src);
    h.e.enter_normal_above_prompt(&h.src);
    assert_eq!(h.e.mode(), Mode::Normal);
    assert_eq!(h.cursor(), (0, 2));

    let mut src = FakeTextSource::from_lines(40, &["old", "$ ls"]);
    src.set_live_cursor(gp(1, 2));
    src.evict(1);
    let mut h = H::from_src(src);
    h.e.enter_normal_above_prompt(&h.src);
    assert_eq!(h.cursor(), (1, 2), "first surviving row after eviction");
}
