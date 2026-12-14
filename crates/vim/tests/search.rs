//! `/`, `?`, `n`, `N`, `*`, `#`, smartcase and wrapped-line matching.

mod common;

use common::H;
use vim::test_support::gp;
use vim::{Effect, LineId, Mode, find_matches};

/// cols = 12; row 4..5 is one logical line "zzzzzzzzzzbar baz" wrapped so
/// that "bar" straddles the soft wrap ("…ba" | "r baz").
fn text() -> H {
    H::new(
        12,
        &[
            "foo bar",
            "the barbecue",
            "BAR none",
            "nothing",
            "zzzzzzzzzzbar baz",
        ],
    )
}

#[test]
fn incremental_typing_emits_updates() {
    let mut h = text().normal_at(0, 0);
    let fx = h.feed("/");
    assert_eq!(
        fx,
        vec![Effect::EnterMode(Mode::Search { backward: false })]
    );
    let fx = h.feed("ba");
    assert_eq!(
        fx,
        vec![
            Effect::SearchUpdate {
                query: "b".into(),
                backward: false
            },
            Effect::SearchUpdate {
                query: "ba".into(),
                backward: false
            },
        ]
    );
    assert_eq!(h.e.search_query(), Some("ba"));
    assert_eq!(h.cursor(), (0, 0), "cursor stays until <CR>");
    h.feed("<BS><BS><BS>");
    assert_eq!(h.e.mode(), Mode::Normal, "<BS> on empty query cancels");
}

#[test]
fn confirm_n_and_wrap() {
    let mut h = text().normal_at(0, 0);
    let fx = h.feed("/bar<CR>");
    assert_eq!(h.cursor(), (0, 4));
    assert_eq!(h.e.mode(), Mode::Normal);
    assert!(fx.contains(&Effect::SearchUpdate {
        query: "bar".into(),
        backward: false
    }));
    h.feed("n");
    assert_eq!(h.cursor(), (1, 4));
    assert!(h.has(&Effect::SearchNext { reverse: false }));
    h.feed("n");
    assert_eq!(
        h.cursor(),
        (2, 0),
        "smartcase: lowercase query ignores case"
    );
    h.feed("n");
    assert_eq!(h.cursor(), (4, 10), "match straddling a soft wrap");
    h.feed("n");
    assert_eq!(h.cursor(), (0, 4));
    assert!(h.has(&Effect::StatusMessage(
        "search hit BOTTOM, continuing at TOP".into()
    )));
    h.feed("N");
    assert_eq!(h.cursor(), (4, 10));
    assert!(h.has(&Effect::SearchNext { reverse: true }));
    h.feed("2n");
    assert_eq!(h.cursor(), (1, 4));
}

#[test]
fn smartcase_uppercase_is_exact() {
    let mut h = text().normal_at(0, 0);
    h.feed("/BAR<CR>");
    assert_eq!(h.cursor(), (2, 0));
    h.feed("n");
    assert_eq!(h.cursor(), (2, 0), "only one exact-case match");
    h.feed("/Nope<CR>");
    assert!(h.bell());
    assert!(
        h.fx.iter()
            .any(|f| matches!(f, Effect::StatusMessage(m) if m.starts_with("E486")))
    );
}

#[test]
fn backward_search() {
    let mut h = text().normal_at(2, 0);
    let fx = h.feed("?");
    assert_eq!(fx, vec![Effect::EnterMode(Mode::Search { backward: true })]);
    h.feed("bar<CR>");
    assert_eq!(h.cursor(), (1, 4));
    h.feed("n");
    assert_eq!(h.cursor(), (0, 4), "n continues backwards");
    h.feed("N");
    assert_eq!(h.cursor(), (1, 4));
}

#[test]
fn escape_cancels_and_restores_previous_query() {
    let mut h = text().normal_at(0, 0);
    h.feed("/bar<CR>");
    let fx = h.feed("/zzz<Esc>");
    assert_eq!(h.e.mode(), Mode::Normal);
    assert_eq!(h.cursor(), (0, 4));
    assert_eq!(
        fx.last(),
        Some(&Effect::SearchUpdate {
            query: "bar".into(),
            backward: false
        })
    );
    assert_eq!(h.e.search_query(), Some("bar"));
    // empty <CR> reuses the last query
    h.feed("/<CR>");
    assert_eq!(h.cursor(), (1, 4));
}

#[test]
fn search_as_operator_motion() {
    let mut h = text().normal_at(0, 0);
    h.feed("y/bar<CR>");
    assert_eq!(h.yank_text(), "foo ");
    assert_eq!(h.cursor(), (0, 0));
    h.feed("\"ay/the<CR>");
    assert_eq!(
        h.yanked(),
        Some(('a', "foo bar\n".into(), true)),
        "exclusive motion ending in col 0 from line start becomes linewise"
    );
    h.feed("ly/the<CR>");
    assert_eq!(
        h.yank_text(),
        "oo bar",
        "otherwise the end moves to the previous eol"
    );
}

#[test]
fn search_extends_visual_selection() {
    let mut h = text().normal_at(0, 0);
    h.feed("v/bar<CR>");
    assert_eq!(h.e.mode(), Mode::Visual);
    assert_eq!(h.cursor(), (0, 4));
    h.feed("y");
    assert_eq!(h.yank_text(), "foo b");
}

#[test]
fn star_and_hash() {
    let mut h = text().normal_at(0, 5);
    h.feed("*");
    assert_eq!(h.cursor(), (1, 4));
    assert_eq!(h.e.search_query(), Some("bar"));
    h.feed("N");
    assert_eq!(h.cursor(), (0, 4));
    h.feed("#");
    assert_eq!(h.cursor(), (4, 10), "# searches backwards (wrapping)");
    let mut h = text().normal_at(0, 3);
    h.feed("*");
    assert!(h.bell(), "no word under cursor");
}

#[test]
fn search_is_a_jump() {
    let mut h = text().normal_at(0, 0);
    h.feed("/none<CR>");
    assert_eq!(h.cursor(), (2, 4));
    h.feed("<C-o>");
    assert_eq!(h.cursor(), (0, 0));
}

#[test]
fn nohlsearch_clears_highlight() {
    let mut h = text().normal_at(0, 0);
    let fx = h.feed(":noh<CR>");
    assert!(fx.contains(&Effect::SearchUpdate {
        query: String::new(),
        backward: false
    }));
}

#[test]
fn find_matches_for_highlighting() {
    let h = text();
    let m = find_matches(&h.src, "bar", LineId(0)..=LineId(5));
    assert_eq!(
        m,
        vec![
            (gp(0, 4), gp(0, 6)),
            (gp(1, 4), gp(1, 6)),
            (gp(2, 0), gp(2, 2)),
            (gp(4, 10), gp(5, 0)),
        ]
    );
    assert!(find_matches(&h.src, "", LineId(0)..=LineId(5)).is_empty());
    assert_eq!(find_matches(&h.src, "bar", LineId(5)..=LineId(5)).len(), 1);
}
