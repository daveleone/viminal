mod common;
use common::H;
use vim::{Effect, ExCmd, Mode};

#[test]
fn tabs_and_write() {
    let mut h = H::new(20, &["abc"]).normal_at(0, 0);
    for (keys, cmd) in [
        ("gt", ExCmd::TabNext),
        ("gT", ExCmd::TabPrev),
        (":tabe<CR>", ExCmd::TabNew),
        (":tabnew<CR>", ExCmd::TabNew),
        (":tabn<CR>", ExCmd::TabNext),
        (":tabnext<CR>", ExCmd::TabNext),
        (":tabp<CR>", ExCmd::TabPrev),
        (":tabprev<CR>", ExCmd::TabPrev),
        (":tabc<CR>", ExCmd::TabClose),
        (":tabclose<CR>", ExCmd::TabClose),
        (
            ":w /tmp/my  file<CR>",
            ExCmd::WriteFile("/tmp/my  file".into()),
        ),
    ] {
        assert!(h.feed(keys).contains(&Effect::ExCommand(cmd)), "{keys}");
    }
}

#[test]
fn export_preserves_blank_lines_and_skips_evicted_rows() {
    let mut h = H::new(4, &["old", "abc\u{754c}z", "", "end", ""]);
    h.src.evict(1);
    assert_eq!(h.e.extract_all_text(&h.src), "abc\u{754c}z\n\nend\n");
}

#[test]
fn repeat_recomputes_at_current_cursor() {
    let mut h = H::new(20, &["one two", "three four"]).normal_at(0, 0);
    h.feed("\"ayiw");
    h.feed("w.");
    assert_eq!(h.yanked(), Some(('a', "two".into(), false)));
    h.feed("0yw");
    h.feed("j.");
    assert_eq!(h.yank_text(), "three ");
    h.feed("yy");
    h.feed("k.");
    assert_eq!(h.yank_text(), "one two\n");
    h.feed("gP");
    assert!(
        h.feed(".")
            .contains(&Effect::PasteToPrompt("one two\n".into()))
    );
    h.feed("gp");
    assert_eq!(h.e.mode(), Mode::Terminal);
    h.e.enter_normal(&h.src);
    assert!(
        h.feed(".")
            .contains(&Effect::PasteToPrompt("one two\n".into()))
    );
}

#[test]
fn nested_recording_does_not_duplicate_expansions() {
    let mut h = H::new(20, &["abcdefghijk"]).normal_at(0, 0);
    h.feed("qa");
    assert_eq!(h.e.recording_register(), Some('a'));
    h.feed("lq");
    assert_eq!(h.e.recording_register(), None);
    h.feed("qb@alq");
    assert_eq!(h.cursor(), (0, 3));
    h.feed("@b@@");
    assert_eq!(h.cursor(), (0, 7));
    h.feed("2@a");
    assert_eq!(h.cursor(), (0, 9));
    h.feed("@z");
    assert!(h.bell());
}

#[test]
fn recursion_and_step_limits() {
    let mut h = H::new(20, &["abc"]).normal_at(0, 0);
    h.feed("qa@aq");
    h.feed("@a");
    assert!(h.bell());
    h.feed("qbgtq");
    let effects = h.feed("10001@b");
    assert!(h.bell());
    assert_eq!(
        effects
            .iter()
            .filter(|e| **e == Effect::ExCommand(ExCmd::TabNext))
            .count(),
        5000
    );
    h.feed("l");
    assert_eq!(h.cursor(), (0, 1));
}

#[test]
fn recording_stops_before_terminal_passthrough() {
    let mut h = H::new(20, &["abc"]).normal_at(0, 0);
    h.feed("qai");
    assert_eq!(h.e.recording_register(), None);
    assert_eq!(h.e.mode(), Mode::Terminal);
}
