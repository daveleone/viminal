//! OSC 133 semantic zones: `[[ ]] [o ]o [e ]e`, `ic ac io ao`, `<CR>`, `gi`.

mod common;

use common::H;
use vim::test_support::{FakeTextSource, gp};
use vim::{Effect, LineId, Mode, SemanticZone};

fn zone(
    id: u64,
    a: u64,
    b: Option<(u64, usize)>,
    c: Option<u64>,
    d: Option<(u64, i32)>,
) -> SemanticZone {
    SemanticZone {
        id,
        prompt_start: gp(a, 0),
        input_start: b.map(|(l, c)| gp(l, c)),
        output_start: c.map(LineId),
        end: d.map(|(l, code)| (LineId(l), code)),
    }
}

/// row 0 "$ ls -la"      zone 0: A0 B(0,2) C1 D(4)=0
/// row 1..3 output
/// row 4 "$ false"       zone 1: A4 B(4,2) C5 D(5)=1   (no output)
/// row 5 "$ make"        zone 2: A5 B(5,2) C6 D(9)=2
/// row 6..7 output, row 8 blank
/// row 9 "$ "            zone 3: live prompt
fn shell() -> H {
    let mut src = FakeTextSource::from_lines(
        40,
        &[
            "$ ls -la",
            "total 2",
            "a.txt",
            "b.txt",
            "$ false",
            "$ make",
            "cc main.c",
            "error: boom",
            "",
            "$ ",
        ],
    );
    src.add_zone(zone(0, 0, Some((0, 2)), Some(1), Some((4, 0))));
    src.add_zone(zone(1, 4, Some((4, 2)), Some(5), Some((5, 1))));
    src.add_zone(zone(2, 5, Some((5, 2)), Some(6), Some((9, 2))));
    src.add_zone(zone(3, 9, Some((9, 2)), None, None));
    src.set_live_cursor(gp(9, 2));
    H::from_src(src)
}

#[test]
fn prompt_jumps() {
    let mut h = shell().normal_at(9, 2);
    h.feed("[[");
    assert_eq!(h.cursor(), (5, 0));
    h.feed("[[");
    assert_eq!(h.cursor(), (4, 0));
    h.feed("]]");
    assert_eq!(h.cursor(), (5, 0));
    h.feed("G2[[");
    assert_eq!(h.cursor(), (4, 0));
    h.feed("gg[[");
    assert!(h.bell(), "no prompt above the first");
    h.feed("3]]");
    assert_eq!(h.cursor(), (9, 0));
}

#[test]
fn prompt_jumps_are_linewise_under_operator() {
    let mut h = shell().normal_at(0, 3);
    h.feed("y]]");
    assert_eq!(
        h.yanked(),
        Some((
            '+',
            "$ ls -la\ntotal 2\na.txt\nb.txt\n$ false\n".into(),
            true
        ))
    );
}

#[test]
fn output_jumps() {
    let mut h = shell().normal_at(0, 0);
    h.feed("]o");
    assert_eq!(h.cursor(), (1, 0));
    h.feed("]o]o");
    assert_eq!(h.cursor(), (6, 0));
    h.feed("[o");
    assert_eq!(h.cursor(), (5, 0));
}

#[test]
fn failed_command_jumps() {
    let mut h = shell().normal_at(0, 0);
    h.feed("]e");
    assert_eq!(h.cursor(), (4, 0), "`false` exited 1");
    h.feed("]e");
    assert_eq!(h.cursor(), (5, 0), "`make` exited 2");
    h.feed("]e");
    assert!(h.bell());
    h.feed("G[e");
    assert_eq!(h.cursor(), (5, 0));
    h.feed("[e[e");
    assert!(h.bell(), "zone 0 succeeded");
    assert_eq!(h.cursor(), (4, 0));
}

#[test]
fn command_text_objects() {
    let mut h = shell().normal_at(2, 0);
    h.feed("yic");
    assert_eq!(h.yanked(), Some(('+', "ls -la".into(), false)));
    assert_eq!(h.cursor(), (0, 2));
    h.feed("yac");
    assert_eq!(h.yank_text(), "$ ls -la");
    let mut h = shell().normal_at(7, 3);
    h.feed("yic");
    assert_eq!(h.yank_text(), "make");
    // live prompt with no input yet
    let mut h = shell().normal_at(9, 0);
    h.feed("yic");
    assert!(h.bell());
}

#[test]
fn output_text_objects() {
    let mut h = shell().normal_at(2, 1);
    h.feed("yio");
    assert_eq!(
        h.yanked(),
        Some(('+', "total 2\na.txt\nb.txt\n".into(), true))
    );
    assert_eq!(h.cursor(), (1, 0));
    h.feed("yao");
    assert_eq!(h.yank_text(), "$ ls -la\ntotal 2\na.txt\nb.txt\n");
    // trailing blank output rows are trimmed
    let mut h = shell().normal_at(6, 0);
    h.feed("yio");
    assert_eq!(h.yank_text(), "cc main.c\nerror: boom\n");
    // command without output
    let mut h = shell().normal_at(4, 0);
    h.feed("yio");
    assert!(h.bell());
    // cursor above every zone
    let mut src = FakeTextSource::from_lines(20, &["banner", "$ x"]);
    src.add_zone(zone(0, 1, Some((1, 2)), None, None));
    let mut h = H::from_src(src).normal_at(0, 0);
    h.feed("yio");
    assert!(h.bell());
}

#[test]
fn visual_output_object() {
    let mut h = shell().normal_at(1, 0);
    h.feed("vio");
    assert_eq!(h.e.mode(), Mode::VisualLine);
    let sel = h.e.selection().unwrap();
    assert_eq!((sel.anchor.line.0, sel.cursor.line.0), (1, 3));
    h.feed("y");
    assert_eq!(h.yank_text(), "total 2\na.txt\nb.txt\n");
    let mut h = shell().normal_at(0, 5);
    h.feed("vic");
    assert_eq!(h.e.mode(), Mode::Visual);
    h.feed("y");
    assert_eq!(h.yank_text(), "ls -la");
}

#[test]
fn enter_on_historical_command_pastes_it() {
    let mut h = shell().normal_at(0, 4);
    let fx = h.feed("<CR>");
    assert!(fx.contains(&Effect::PasteToPrompt("ls -la".into())));
    assert_eq!(h.cursor(), (0, 4));
    // On output rows <CR> is a motion.
    let mut h = shell().normal_at(1, 0);
    h.feed("<CR>");
    assert_eq!(h.cursor(), (2, 0));
}

#[test]
fn gi_goes_to_live_input() {
    let mut h = shell().normal_at(0, 0);
    h.feed("gi");
    assert_eq!(h.cursor().0, 9);
    h.feed("<C-o>");
    assert_eq!(h.cursor(), (0, 0), "gi is a jump");
}

#[test]
fn zones_survive_eviction() {
    let mut h = shell().normal_at(5, 0);
    h.src.evict(2); // rows 0 and 1 are gone; zone 0's prompt is evicted
    h.feed("[[");
    assert_eq!(h.cursor(), (4, 0));
    h.feed("[[");
    assert_eq!(
        h.cursor(),
        (2, 0),
        "evicted prompt clamps to the oldest row"
    );
    h.feed("yio");
    assert_eq!(h.yank_text(), "a.txt\nb.txt\n");
    h.feed("yic");
    assert!(h.bell(), "command row was evicted");
}
