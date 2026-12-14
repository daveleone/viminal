//! Visual, Visual-Line and Visual-Block modes, text objects and extraction.

mod common;

use common::H;
use vim::test_support::{FakeTextSource, gp};
use vim::{Effect, Mode, Selection, SelectionKind, VimEngine};

fn text() -> H {
    H::new(
        60,
        &[
            "let s = \"hello world\";",        // 0
            "call(a, (b + c), [d])",           // 1
            "fn main() {",                     // 2
            "    body();",                     // 3
            "}",                               // 4
            "it's 'quoted' and \\\"esc\\\" x", // 5
        ],
    )
}

#[test]
fn charwise_visual_yank() {
    let mut h = text().normal_at(0, 0);
    let fx = h.feed("v");
    assert_eq!(h.e.mode(), Mode::Visual);
    assert!(fx.contains(&Effect::EnterMode(Mode::Visual)));
    assert!(fx.contains(&Effect::SetSelection(Some(Selection {
        kind: SelectionKind::Char,
        anchor: gp(0, 0),
        cursor: gp(0, 0),
        block_to_eol: false,
    }))));
    h.feed("ee");
    assert_eq!(h.cursor(), (0, 4));
    let fx = h.feed("y");
    assert_eq!(h.yank_text(), "let s");
    assert_eq!(h.e.mode(), Mode::Normal);
    assert!(fx.contains(&Effect::SetSelection(None)));
    assert_eq!(h.cursor(), (0, 0));
}

#[test]
fn visual_o_swaps_ends() {
    let mut h = text().normal_at(0, 4);
    h.feed("vw");
    assert_eq!(h.cursor(), (0, 6));
    h.feed("o");
    assert_eq!(h.cursor(), (0, 4));
    assert_eq!(h.e.selection().unwrap().anchor, gp(0, 6));
    h.feed("b");
    h.feed("y");
    assert_eq!(h.yank_text(), "let s =");
}

#[test]
fn visual_backwards_and_multiline() {
    let mut h = text().normal_at(1, 5);
    h.feed("vk");
    h.feed("y");
    assert_eq!(h.yank_text(), " = \"hello world\";\ncall(a");
    assert_eq!(h.cursor(), (0, 5));
}

#[test]
fn visual_dollar_includes_newline() {
    let mut h = text().normal_at(3, 4);
    h.feed("v$");
    assert!(h.e.selection().unwrap().block_to_eol);
    h.feed("y");
    assert_eq!(h.yank_text(), "body();\n");
}

#[test]
fn visual_line_yank() {
    let mut h = text().normal_at(2, 3);
    h.feed("Vj");
    assert_eq!(h.e.mode(), Mode::VisualLine);
    h.feed("y");
    assert_eq!(
        h.yanked(),
        Some(('+', "fn main() {\n    body();\n".into(), true))
    );
    assert_eq!(h.e.mode(), Mode::Normal);
}

#[test]
fn visual_mode_switching_and_escape() {
    let mut h = text().normal_at(0, 0);
    h.feed("v");
    h.feed("V");
    assert_eq!(h.e.mode(), Mode::VisualLine);
    h.feed("<C-v>");
    assert_eq!(h.e.mode(), Mode::VisualBlock);
    h.feed("<C-v>");
    assert_eq!(h.e.mode(), Mode::Normal);
    h.feed("v<Esc>");
    assert_eq!(h.e.mode(), Mode::Normal);
    assert!(h.e.selection().is_none());
    // gv reselects
    h.feed("vey");
    h.feed("gv");
    assert_eq!(h.e.mode(), Mode::Visual);
    assert_eq!(h.e.selection().unwrap().cursor, gp(0, 2));
}

#[test]
fn big_y_in_visual_is_linewise() {
    let mut h = text().normal_at(3, 6);
    h.feed("vlY");
    assert_eq!(h.yanked(), Some(('+', "    body();\n".into(), true)));
}

#[test]
fn word_objects() {
    let mut h = text().normal_at(0, 10);
    h.feed("yiw");
    assert_eq!(h.yank_text(), "hello");
    h.feed("yaw");
    assert_eq!(h.yank_text(), "hello ");
    h.feed("yiW");
    assert_eq!(h.yank_text(), "\"hello");
    h.feed("yaW");
    assert_eq!(h.yank_text(), "\"hello ");
    // aw at the end of a line takes leading whitespace
    let mut h = H::new(40, &["one two"]).normal_at(0, 5);
    h.feed("yaw");
    assert_eq!(h.yank_text(), " two");
    // on whitespace: iw selects the blanks, aw blanks + word
    let mut h = H::new(40, &["one   two three"]).normal_at(0, 4);
    h.feed("yiw");
    assert_eq!(h.yank_text(), "   ");
    h.feed("yaw");
    assert_eq!(h.yank_text(), "   two");
    // counts
    let mut h = H::new(40, &["one two three four"]).normal_at(0, 0);
    h.feed("y3iw");
    assert_eq!(h.yank_text(), "one two");
    h.feed("y2aw");
    assert_eq!(h.yank_text(), "one two ");
}

#[test]
fn quote_objects() {
    let mut h = text().normal_at(0, 12);
    h.feed("yi\"");
    assert_eq!(h.yank_text(), "hello world");
    h.feed("ya\"");
    assert_eq!(
        h.yank_text(),
        " \"hello world\"",
        "no trailing blank: leading one"
    );
    // cursor before the first quote: next pair on the line
    let mut h = text().normal_at(0, 0);
    h.feed("yi\"");
    assert_eq!(h.yank_text(), "hello world");
    // single quotes with an apostrophe earlier on the line
    let mut h = text().normal_at(5, 8);
    h.feed("yi'");
    assert_eq!(h.yank_text(), "quoted");
    // escaped quotes are skipped
    let mut h = text().normal_at(5, 1);
    h.feed("yi\"");
    assert!(h.bell(), "only escaped quotes on the line");
    // empty quotes
    let mut h = H::new(40, &["x = \"\""]).normal_at(0, 4);
    h.feed("yi\"");
    assert!(h.bell());
    h.feed("ya\"");
    assert_eq!(h.yank_text(), " \"\"");
}

#[test]
fn bracket_objects() {
    let mut h = text().normal_at(1, 10);
    h.feed("yi(");
    assert_eq!(h.yank_text(), "b + c");
    h.feed("ya(");
    assert_eq!(h.yank_text(), "(b + c)");
    h.feed("y2i(");
    assert_eq!(h.yank_text(), "a, (b + c), [d]");
    h.feed("f+yib");
    assert_eq!(h.yank_text(), "b + c");
    // on the opening bracket itself
    let mut h = text().normal_at(1, 4);
    h.feed("yi)");
    assert_eq!(h.yank_text(), "a, (b + c), [d]");
    let mut h = text().normal_at(1, 18);
    h.feed("yi[");
    assert_eq!(h.yank_text(), "d");
    h.feed("ya]");
    assert_eq!(h.yank_text(), "[d]");
    // no enclosing bracket
    let mut h = text().normal_at(0, 0);
    h.feed("yi(");
    assert!(h.bell());
}

#[test]
fn multiline_brace_object_is_linewise() {
    let mut h = text().normal_at(3, 6);
    h.feed("yi{");
    assert_eq!(h.yanked(), Some(('+', "    body();\n".into(), true)));
    h.feed("ya{");
    assert_eq!(h.yank_text(), "{\n    body();\n}");
}

#[test]
fn visual_text_objects() {
    let mut h = text().normal_at(0, 10);
    h.feed("viw");
    let sel = h.e.selection().unwrap();
    assert_eq!((sel.anchor, sel.cursor), (gp(0, 9), gp(0, 13)));
    h.feed("y");
    assert_eq!(h.yank_text(), "hello");
    let mut h = text().normal_at(3, 6);
    h.feed("vi{");
    assert_eq!(h.e.mode(), Mode::VisualLine);
    h.feed("y");
    assert_eq!(h.yank_text(), "    body();\n");
}

// ---------------------------------------------------------------------------
// Visual block
// ---------------------------------------------------------------------------

fn ps() -> H {
    H::new(
        40,
        &[
            "PID   CMD",
            "1     init",
            "42    bash",
            "7",
            "31337 sshd -D",
        ],
    )
}

#[test]
fn block_yank_column() {
    let mut h = ps().normal_at(0, 0);
    h.feed("<C-v>4je");
    assert_eq!(h.e.mode(), Mode::VisualBlock);
    h.feed("y");
    assert_eq!(
        h.yanked(),
        Some(('+', "PID\n1\n42\n7\n31337".into(), false))
    );
    assert_eq!(h.cursor(), (0, 0));
}

#[test]
fn block_ragged_rows_yield_empty_lines() {
    let mut h = ps().normal_at(0, 6);
    h.feed("<C-v>4j3l");
    h.feed("y");
    assert_eq!(h.yank_text(), "CMD\ninit\nbash\n\nsshd");
}

#[test]
fn block_dollar_extends_each_row_to_its_end() {
    let mut h = ps().normal_at(0, 6);
    h.feed("<C-v>4j$");
    assert!(h.e.selection().unwrap().block_to_eol);
    h.feed("y");
    assert_eq!(h.yank_text(), "CMD\ninit\nbash\n\nsshd -D");
}

#[test]
fn block_swap_horizontal_with_big_o() {
    let mut h = ps().normal_at(1, 0);
    h.feed("<C-v>j2l");
    h.feed("O");
    let sel = h.e.selection().unwrap();
    assert_eq!(sel.anchor, gp(1, 2));
    assert_eq!(sel.cursor, gp(2, 0));
    h.feed("o");
    let sel = h.e.selection().unwrap();
    assert_eq!(sel.anchor, gp(2, 0));
}

#[test]
fn block_wide_chars_straddling_edges() {
    // col: 0 1 2 3 4 5
    // r0:  a 中中 b c          (中 at 1-2)
    // r1:  x y 日日 z          (日 at 2-3)
    // r2:  p q r s t
    let src = FakeTextSource::from_lines(20, &["a中bc", "xy日z", "pqrst"]);
    let e = VimEngine::new();
    // Block cols 2..=2: hits 中's spacer (row 0) and 日's lead (row 1).
    let sel = Selection {
        kind: SelectionKind::Block,
        anchor: gp(0, 2),
        cursor: gp(2, 2),
        block_to_eol: false,
    };
    assert_eq!(e.extract_selection_text(&src, &sel), "中\n日\nr");
    // Block cols 3..=4: 日's spacer at col 3 pulls in the whole glyph.
    let sel = Selection {
        kind: SelectionKind::Block,
        anchor: gp(0, 3),
        cursor: gp(2, 4),
        block_to_eol: false,
    };
    assert_eq!(e.extract_selection_text(&src, &sel), "bc\n日z\nst");
    // Cursor on a wide lead widens the block to cover the glyph.
    let mut h = H::from_src(src).normal_at(2, 0);
    h.feed("<C-v>kl");
    assert_eq!(h.cursor(), (1, 1));
    h.feed("k");
    assert_eq!(h.cursor(), (0, 1), "lands on 中's lead");
    // Right edge widened to col 2 by the wide cursor cell; 日 (lead at col 2)
    // overlaps the block and is included whole.
    h.feed("y");
    assert_eq!(h.yank_text(), "a中\nxy日\npqr");
}

#[test]
fn block_strips_trailing_spaces() {
    let src = FakeTextSource::from_lines(20, &["ab    cd", "ef"]);
    let e = VimEngine::new();
    let sel = Selection {
        kind: SelectionKind::Block,
        anchor: gp(0, 0),
        cursor: gp(1, 4),
        block_to_eol: false,
    };
    assert_eq!(e.extract_selection_text(&src, &sel), "ab\nef");
}

#[test]
fn extract_char_and_line_selection_across_wrap() {
    let src = FakeTextSource::from_lines(10, &["hello world foo bar", "next"]);
    let e = VimEngine::new();
    let sel = Selection {
        kind: SelectionKind::Char,
        anchor: gp(1, 2),
        cursor: gp(0, 6),
        block_to_eol: false,
    };
    assert_eq!(e.extract_selection_text(&src, &sel), "world f");
    let sel = Selection {
        kind: SelectionKind::Char,
        anchor: gp(0, 6),
        cursor: gp(1, 4),
        block_to_eol: false,
    };
    assert_eq!(e.extract_selection_text(&src, &sel), "world foo");
    let sel = Selection {
        kind: SelectionKind::Line,
        anchor: gp(1, 0),
        cursor: gp(2, 0),
        block_to_eol: false,
    };
    assert_eq!(
        e.extract_selection_text(&src, &sel),
        "hello world foo bar\nnext\n"
    );
}
