//! Soft-wrap `LogicalLine` stitching, wide characters and cursor normalization.

mod common;

use common::H;
use vim::test_support::{FakeTextSource, gp};
use vim::{CellView, CellWidth, LogicalLine, TextSource, clamp_and_normalize, row_content_len};

/// cols = 10:
///   row 0: "hello worl"  (wrapped)
///   row 1: "d foo bar"   (not wrapped)
///   row 2: "next"
fn wrapped() -> H {
    H::new(10, &["hello world foo bar", "next"])
}

#[test]
fn fake_source_wraps_rows() {
    let h = wrapped();
    assert_eq!(h.src.row_count(), 3);
    assert!(h.src.is_wrapped(gp(0, 0).line));
    assert!(!h.src.is_wrapped(gp(1, 0).line));
    assert_eq!(h.src.row_text(gp(1, 0).line), "d foo bar");
}

#[test]
fn logical_line_stitches_wrapped_rows() {
    let h = wrapped();
    let l = LogicalLine::at(&h.src, gp(1, 0).line).unwrap();
    assert_eq!(l.first, gp(0, 0).line);
    assert_eq!(l.last, gp(1, 0).line);
    assert_eq!(l.text(), "hello world foo bar");
    assert_eq!(l.pos_map[10], gp(1, 0));
    assert_eq!(l.index_of(gp(1, 2)), 12);
    let n = LogicalLine::at(&h.src, gp(2, 0).line).unwrap();
    assert_eq!(n.text(), "next");
}

#[test]
fn trailing_blanks_are_trimmed_on_unwrapped_rows() {
    let mut src = FakeTextSource::new(10);
    src.push_row(
        "ab   "
            .chars()
            .map(|c| CellView::new(c, CellWidth::Normal))
            .collect(),
        false,
    );
    src.push_row(Vec::new(), false);
    // Content below keeps the blank row from being a trailing screen row.
    src.push_row(vec![CellView::new('x', CellWidth::Normal)], false);
    assert_eq!(row_content_len(&src, gp(0, 0).line), 2);
    assert_eq!(row_content_len(&src, gp(1, 0).line), 0);
    let mut h = H::from_src(src).normal_at(0, 0);
    h.feed("$");
    assert_eq!(h.cursor(), (0, 1), "$ lands on the last non-empty char");
    h.feed("j$");
    assert_eq!(h.cursor(), (1, 0), "$ on a blank row is col 0");
}

#[test]
fn motions_cross_soft_wraps() {
    let mut h = wrapped().normal_at(0, 0);
    h.feed("w");
    assert_eq!(h.cursor(), (0, 6)); // world
    h.feed("w");
    assert_eq!(h.cursor(), (1, 2), "w continues on the wrapped row"); // foo
    h.feed("b");
    assert_eq!(h.cursor(), (0, 6));
    h.feed("e");
    assert_eq!(h.cursor(), (1, 0), "word end across the wrap");
    h.feed("$");
    assert_eq!(h.cursor(), (1, 8), "$ is the end of the logical line");
    h.feed("0");
    assert_eq!(h.cursor(), (0, 0), "0 is the start of the logical line");
    h.feed("9l");
    assert_eq!(h.cursor(), (0, 9));
    h.feed("l");
    assert_eq!(h.cursor(), (1, 0), "l steps across the wrap");
}

#[test]
fn yank_over_soft_wrap() {
    let mut h = wrapped().normal_at(0, 6);
    h.feed("yiw");
    assert_eq!(h.yank_text(), "world", "word split across rows");
    h.feed("yy");
    assert_eq!(h.yank_text(), "hello world foo bar\n");
    h.feed("y$");
    assert_eq!(h.yank_text(), "world foo bar");
    let mut h = wrapped().normal_at(1, 4);
    h.feed("yy");
    assert_eq!(
        h.yank_text(),
        "hello world foo bar\n",
        "yy from a continuation row"
    );
    h.feed("2yy");
    assert_eq!(h.yank_text(), "hello world foo bar\nnext\n");
}

#[test]
fn wide_chars_cursor_snaps_to_lead() {
    // "a中b": a=0, 中=1(lead),2(spacer), b=3
    let mut h = H::new(10, &["a中b", "xxxxxxx"]).normal_at(0, 0);
    h.feed("l");
    assert_eq!(h.cursor(), (0, 1));
    h.feed("l");
    assert_eq!(h.cursor(), (0, 3));
    h.feed("h");
    assert_eq!(h.cursor(), (0, 1));
    // j/k onto a spacer column snaps left
    h.feed("j2lk");
    assert_eq!(h.cursor(), (0, 3));
    h.feed("jhk");
    assert_eq!(h.cursor(), (0, 1), "col 2 is a spacer -> lead at col 1");
    h.feed("yl");
    assert_eq!(h.yank_text(), "中");
}

#[test]
fn normalize_wide_spacer_and_leading_spacer() {
    // cols = 5: "abcd中e" -> row0 "abcd" + LeadingWideCharSpacer, row1 "中e"
    let src = FakeTextSource::from_lines(5, &["abcd中e"]);
    assert_eq!(
        src.cell(gp(0, 4)).unwrap().width,
        CellWidth::LeadingWideCharSpacer
    );
    assert_eq!(src.cell(gp(1, 0)).unwrap().width, CellWidth::WideLead);
    assert_eq!(src.cell(gp(1, 1)).unwrap().width, CellWidth::WideSpacer);
    assert_eq!(clamp_and_normalize(&src, gp(1, 1), false), gp(1, 0));
    // The leading spacer is trimmed from the row's content.
    assert_eq!(row_content_len(&src, gp(0, 0).line), 4);
    assert_eq!(clamp_and_normalize(&src, gp(0, 4), true), gp(1, 0));
    assert_eq!(clamp_and_normalize(&src, gp(0, 9), false), gp(0, 3));
    // Line clamped into bounds.
    assert_eq!(clamp_and_normalize(&src, gp(99, 0), false), gp(1, 0));

    let l = LogicalLine::at(&src, gp(1, 0).line).unwrap();
    assert_eq!(l.text(), "abcd中e");
    assert_eq!(
        l.pos_map,
        vec![gp(0, 0), gp(0, 1), gp(0, 2), gp(0, 3), gp(1, 0), gp(1, 2)]
    );
}

#[test]
fn motions_over_leading_wide_char_spacer() {
    let mut h = H::from_src(FakeTextSource::from_lines(5, &["abcd中e"])).normal_at(0, 3);
    h.feed("l");
    assert_eq!(h.cursor(), (1, 0), "skips the LeadingWideCharSpacer");
    h.feed("l");
    assert_eq!(h.cursor(), (1, 2));
    h.feed("0$");
    assert_eq!(h.cursor(), (1, 2));
    h.feed("yy");
    assert_eq!(h.yank_text(), "abcd中e\n");
    h.feed("0yiw");
    assert_eq!(h.yank_text(), "abcd中e");
}

#[test]
fn emoji_and_cjk_words() {
    let mut h = H::new(40, &["日本語 text 🎉 done"]).normal_at(0, 0);
    h.feed("yiw");
    assert_eq!(h.yank_text(), "日本語");
    h.feed("w");
    assert_eq!(h.cursor(), (0, 7));
    h.feed("w");
    assert_eq!(h.cursor(), (0, 12), "emoji is its own (punct) word");
    h.feed("yl");
    assert_eq!(h.yank_text(), "🎉");
    h.feed("w");
    assert_eq!(h.cursor(), (0, 15));
}

#[test]
fn empty_source_is_safe() {
    let src = FakeTextSource::new(10);
    let mut e = vim::VimEngine::new();
    e.enter_normal(&src);
    for k in vim::test_support::keys("jkhlwbeG$0yyviwy/x<CR>n[[") {
        let _ = e.handle_key(k, &src, false);
    }
    assert!(src.line_bounds().is_none());
}
