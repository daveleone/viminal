//! Motions and the inclusive/exclusive/linewise matrix.

mod common;

use common::H;
use vim::{Effect, LineId};

fn text() -> H {
    H::new(
        60,
        &[
            "foo bar baz",           // 0
            "  indented.call(x, y)", // 1
            "",                      // 2
            "path/to/file.rs:42 ok", // 3
            "end",                   // 4
        ],
    )
}

#[test]
fn hjkl_and_sticky_column() {
    let mut h = text().normal_at(0, 8);
    h.feed("j");
    assert_eq!(h.cursor(), (1, 8));
    h.feed("j");
    assert_eq!(h.cursor(), (2, 0), "empty line clamps to col 0");
    h.feed("j");
    assert_eq!(h.cursor(), (3, 8), "desired column restored");
    h.feed("k2h");
    assert_eq!(h.cursor(), (2, 0));
    h.feed("5k");
    assert_eq!(h.cursor(), (0, 8), "curswant survives a failed h");
    h.feed("0");
    h.feed("k");
    assert!(h.bell(), "k at the top fails");
    h.feed("$");
    assert_eq!(h.cursor(), (0, 10));
    h.feed("j");
    assert_eq!(h.cursor(), (1, 20), "$ sticks to end of line");
    h.feed("jj");
    assert_eq!(h.cursor(), (3, 20));
}

#[test]
fn l_stops_at_last_char_but_yl_takes_it() {
    let mut h = text().normal_at(4, 1);
    h.feed("5l");
    assert_eq!(h.cursor(), (4, 2));
    h.feed("l");
    assert!(h.bell());
    h.feed("yl");
    assert_eq!(h.yank_text(), "d");
}

#[test]
fn small_word_motions() {
    let mut h = text().normal_at(1, 0);
    h.feed("w");
    assert_eq!(h.cursor(), (1, 2)); // indented
    h.feed("w");
    assert_eq!(h.cursor(), (1, 10)); // .
    h.feed("w");
    assert_eq!(h.cursor(), (1, 11)); // call
    h.feed("e");
    assert_eq!(h.cursor(), (1, 14)); // l of call
    h.feed("b");
    assert_eq!(h.cursor(), (1, 11));
    h.feed("ge");
    assert_eq!(h.cursor(), (1, 10)); // .
}

#[test]
fn big_word_motions() {
    let mut h = text().normal_at(3, 0);
    h.feed("W");
    assert_eq!(h.cursor(), (3, 19)); // ok
    h.feed("B");
    assert_eq!(h.cursor(), (3, 0));
    h.feed("E");
    assert_eq!(h.cursor(), (3, 17)); // 2 of :42
    h.feed("gE");
    assert_eq!(h.cursor(), (2, 0), "gE stops on the empty line");
}

#[test]
fn w_crosses_lines_and_stops_on_empty_line() {
    let mut h = text().normal_at(1, 20);
    h.feed("w");
    assert_eq!(h.cursor(), (2, 0));
    h.feed("w");
    assert_eq!(h.cursor(), (3, 0));
    h.feed("b");
    assert_eq!(h.cursor(), (2, 0));
    h.feed("b");
    assert_eq!(h.cursor(), (1, 20));
    // e skips the empty line
    let mut h = text().normal_at(1, 20);
    h.feed("e");
    assert_eq!(h.cursor(), (3, 3));
}

#[test]
fn yw_ye_ydollar_inclusivity() {
    let mut h = text().normal_at(0, 0);
    h.feed("yw");
    assert_eq!(h.yank_text(), "foo ", "w is exclusive");
    h.feed("ye");
    assert_eq!(h.yank_text(), "foo", "e is inclusive");
    h.feed("y$");
    assert_eq!(h.yank_text(), "foo bar baz", "$ is inclusive, no newline");
    h.feed("w");
    h.feed("yb");
    assert_eq!(
        h.yank_text(),
        "foo ",
        "b is exclusive (cursor char excluded)"
    );
    assert_eq!(h.cursor(), (0, 0), "cursor moves to start of yanked text");
}

#[test]
fn yw_on_last_word_stops_at_end_of_line() {
    let mut h = text().normal_at(0, 8);
    h.feed("yw");
    assert_eq!(h.yank_text(), "baz", "no newline / next-line text");
    h.feed("y2w");
    assert_eq!(
        h.yank_text(),
        "baz\n  indented",
        "only the last word step stops at eol (Vim)"
    );
    let mut h = text().normal_at(0, 4);
    h.feed("y2w");
    assert_eq!(h.yank_text(), "bar baz");
}

#[test]
fn exclusive_motion_ending_at_column_zero() {
    // `y}`-style: an exclusive motion ending at col 0 of a later line excludes
    // the newline. `yw` from the last char of a line onto the empty line.
    let mut h = text().normal_at(1, 20);
    h.feed("yw");
    assert_eq!(h.yank_text(), ")");
}

#[test]
fn line_position_motions() {
    let mut h = text().normal_at(1, 12);
    h.feed("0");
    assert_eq!(h.cursor(), (1, 0));
    h.feed("^");
    assert_eq!(h.cursor(), (1, 2));
    h.feed("$");
    assert_eq!(h.cursor(), (1, 20));
    h.feed("g_");
    assert_eq!(h.cursor(), (1, 20));
    h.feed("y^");
    assert_eq!(h.yank_text(), "indented.call(x, y", "^ is exclusive");
    h.feed("2$");
    assert_eq!(h.cursor(), (2, 0));
    let mut h = text().normal_at(1, 2);
    h.feed("y2$");
    assert_eq!(h.yank_text(), "indented.call(x, y)\n");
}

#[test]
fn y_dollar_on_empty_line_yanks_nothing() {
    let mut h = text().normal_at(2, 0);
    h.feed("y$");
    assert!(h.yanked().is_none());
}

#[test]
fn find_and_till() {
    let mut h = text().normal_at(1, 0);
    h.feed("f(");
    assert_eq!(h.cursor(), (1, 15));
    h.feed("0t(");
    assert_eq!(h.cursor(), (1, 14));
    h.feed(";");
    assert_eq!(
        h.cursor(),
        (1, 14),
        "t; skips the adjacent match, none further"
    );
    h.feed("0f,");
    assert_eq!(h.cursor(), (1, 17));
    h.feed("F.");
    assert_eq!(h.cursor(), (1, 10));
    h.feed("$T(");
    assert_eq!(h.cursor(), (1, 16));
    h.feed("fz");
    assert!(h.bell());
}

#[test]
fn find_repeat_with_count_and_reverse() {
    let mut h = H::new(40, &["a-b-c-d-e"]).normal_at(0, 0);
    h.feed("f-");
    assert_eq!(h.cursor(), (0, 1));
    h.feed(";");
    assert_eq!(h.cursor(), (0, 3));
    h.feed("2;");
    assert_eq!(h.cursor(), (0, 7));
    h.feed(",");
    assert_eq!(h.cursor(), (0, 5));
    h.feed("0t-;");
    assert_eq!(
        h.cursor(),
        (0, 2),
        "; after t jumps to before the next match"
    );
}

#[test]
fn f_t_inclusivity_under_operator() {
    let mut h = text().normal_at(1, 2);
    h.feed("yf(");
    assert_eq!(h.yank_text(), "indented.call(", "f is inclusive");
    h.feed("yt(");
    assert_eq!(
        h.yank_text(),
        "indented.call",
        "t is inclusive of the char before"
    );
    h.feed("$yF(");
    assert_eq!(h.yank_text(), "(x, y", "F is exclusive (Vim)");
    h.feed("$yT(");
    assert_eq!(h.yank_text(), "x, y");
}

#[test]
fn gg_and_g_are_linewise_jumps() {
    let mut h = text().normal_at(1, 5);
    let fx = h.feed("G");
    assert_eq!(h.cursor(), (4, 0));
    assert!(fx.contains(&Effect::SnapToBottom));
    h.feed("gg");
    assert_eq!(h.cursor(), (0, 0));
    h.feed("2G");
    assert_eq!(h.cursor(), (1, 2), "count G goes to first non-blank of row");
    h.feed("3gg");
    assert_eq!(h.cursor(), (2, 0));
    let mut h = text().normal_at(1, 5);
    h.feed("yj");
    assert_eq!(
        h.yanked(),
        Some(('+', "  indented.call(x, y)\n\n".into(), true))
    );
    h.feed("yk");
    assert_eq!(h.yank_text(), "foo bar baz\n  indented.call(x, y)\n");
    assert_eq!(h.cursor().0, 0, "yk moves to the upper line");
    h.feed("yG");
    assert_eq!(h.yank_text().lines().count(), 5);
}

#[test]
fn g_skips_trailing_blank_screen_rows() {
    let mut h = H::new(20, &["$ ls", "a", "$ ", "", "", ""]);
    h.src.set_live_cursor(vim::test_support::gp(2, 2));
    h.e.enter_normal(&h.src);
    h.feed("ggG");
    assert_eq!(h.cursor(), (2, 0));
}

#[test]
fn screen_relative_motions() {
    let lines: Vec<String> = (0..50).map(|i| format!("line {i}")).collect();
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let mut h = H::new(20, &refs).normal_at(25, 0);
    h.e.set_viewport(LineId(20), 10);
    h.feed("H");
    assert_eq!(h.cursor(), (20, 0));
    h.feed("L");
    assert_eq!(h.cursor(), (29, 0));
    h.feed("M");
    assert_eq!(h.cursor(), (24, 0));
    h.feed("3H");
    assert_eq!(h.cursor(), (22, 0));
    h.feed("2L");
    assert_eq!(h.cursor(), (28, 0));
}

#[test]
fn half_and_full_page_scrolling() {
    let lines: Vec<String> = (0..100).map(|i| format!("row {i}")).collect();
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let mut h = H::new(20, &refs).normal_at(50, 0);
    h.e.set_viewport(LineId(45), 10);
    let fx = h.feed("<C-d>");
    assert!(fx.contains(&Effect::ScrollLines(5)));
    assert_eq!(h.cursor(), (55, 0));
    let fx = h.feed("<C-u>");
    assert!(fx.contains(&Effect::ScrollLines(-5)));
    assert_eq!(h.cursor(), (50, 0));
    let fx = h.feed("<C-f>");
    assert!(fx.contains(&Effect::ScrollLines(8)));
    assert_eq!(h.cursor(), (58, 0));
    let fx = h.feed("<C-b>");
    assert!(fx.contains(&Effect::ScrollLines(-8)));
    let fx = h.feed("3<C-d>");
    assert!(fx.contains(&Effect::ScrollLines(3)));
    // At the very top, <C-u> moves the cursor but cannot scroll.
    h.feed("gg");
    let fx = h.feed("<C-u>");
    assert!(h.bell() || fx.iter().all(|f| !matches!(f, Effect::ScrollLines(_))));
}

#[test]
fn ctrl_e_ctrl_y_scroll_keep_cursor_visible() {
    let lines: Vec<String> = (0..40).map(|i| format!("row {i}")).collect();
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let mut h = H::new(20, &refs).normal_at(10, 0);
    h.e.set_viewport(LineId(10), 10);
    let fx = h.feed("<C-e>");
    assert!(fx.contains(&Effect::ScrollLines(1)));
    assert_eq!(h.cursor(), (11, 0), "cursor dragged into view");
    h.feed("2<C-y>");
    assert_eq!(h.cursor(), (11, 0));
}

#[test]
fn cursor_leaving_viewport_scrolls() {
    let lines: Vec<String> = (0..40).map(|i| format!("row {i}")).collect();
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let mut h = H::new(20, &refs).normal_at(10, 0);
    h.e.set_viewport(LineId(5), 10);
    let fx = h.feed("10j");
    assert!(fx.contains(&Effect::ScrollToLine(LineId(11))));
    let fx = h.feed("gg");
    assert!(fx.contains(&Effect::ScrollToLine(LineId(0))));
}

#[test]
fn enter_and_minus_line_motions() {
    let mut h = text().normal_at(0, 5);
    h.feed("<CR>");
    assert_eq!(h.cursor(), (1, 2));
    h.feed("+");
    assert_eq!(h.cursor(), (2, 0));
    h.feed("-");
    assert_eq!(h.cursor(), (1, 2));
}
