//! Terminal passthrough, count/register/operator grammar and `0` disambiguation.

mod common;

use common::H;
use vim::test_support::keys;
use vim::{Effect, GridPos, KeyCode, LineId, MAX_COUNT, Mode, PaneCmd, VimKey};

fn lines() -> H {
    H::new(
        40,
        &[
            "alpha beta gamma",
            "one two three four",
            "",
            "last line here",
        ],
    )
}

// ---------------------------------------------------------------------------
// Terminal mode
// ---------------------------------------------------------------------------

#[test]
fn terminal_mode_passes_everything_through() {
    let mut h = lines();
    for k in keys("ls<CR><C-w><Esc><C-c>") {
        let fx = h.e.handle_key(k, &h.src, false);
        assert_eq!(fx, vec![Effect::PassThrough(k)]);
    }
    assert_eq!(h.e.mode(), Mode::Terminal);
}

#[test]
fn ctrl_backslash_ctrl_n_enters_normal_at_live_cursor() {
    let mut h = lines();
    h.src.set_live_cursor(GridPos::new(LineId(3), 5));
    assert!(h.feed("<C-\\>").is_empty(), "prefix is withheld");
    assert_eq!(h.e.showcmd(), "^\\");
    let fx = h.feed("<C-n>");
    assert_eq!(h.e.mode(), Mode::Normal);
    assert_eq!(
        fx,
        vec![
            Effect::EnterMode(Mode::Normal),
            Effect::MoveCursor(GridPos::new(LineId(3), 5)),
        ]
    );
    assert_eq!(h.e.showcmd(), "");
}

#[test]
fn ctrl_backslash_followed_by_other_key_flushes_both() {
    let mut h = lines();
    let fx = h.feed("<C-\\>x");
    assert_eq!(
        fx,
        vec![
            Effect::PassThrough(VimKey::ctrl('\\')),
            Effect::PassThrough(VimKey::char('x')),
        ]
    );
    // Double prefix: first one flushed, second still pending.
    let fx = h.feed("<C-\\><C-\\>");
    assert_eq!(fx, vec![Effect::PassThrough(VimKey::ctrl('\\'))]);
    assert_eq!(
        h.e.flush_timeout(),
        vec![Effect::PassThrough(VimKey::ctrl('\\'))]
    );
    assert!(h.e.flush_timeout().is_empty());
}

#[test]
fn strict_passthrough_lock() {
    let mut h = lines();
    h.feed("<C-\\><C-p>");
    assert!(h.e.strict_passthrough());
    assert!(matches!(h.fx.as_slice(), [Effect::StatusMessage(_)]));
    // <C-\><C-n> no longer enters Normal mode: both keys reach the PTY.
    let fx = h.feed("<C-\\><C-n>");
    assert_eq!(
        fx,
        vec![
            Effect::PassThrough(VimKey::ctrl('\\')),
            Effect::PassThrough(VimKey::ctrl('n')),
        ]
    );
    assert_eq!(h.e.mode(), Mode::Terminal);
    h.feed("<C-\\><C-p>");
    assert!(!h.e.strict_passthrough());
    h.feed("<C-\\><C-n>");
    assert_eq!(h.e.mode(), Mode::Normal);
}

#[test]
fn entered_from_tui_is_recorded() {
    let mut h = lines();
    for k in keys("<C-\\><C-n>") {
        h.e.handle_key(k, &h.src, true);
    }
    assert_eq!(h.e.mode(), Mode::Normal);
    assert!(h.e.entered_from_tui());
    h.feed("i");
    assert!(!h.e.entered_from_tui());
}

#[test]
fn insert_keys_return_to_terminal_and_snap() {
    for k in ["i", "a", "I", "A"] {
        let mut h = lines().normal_at(0, 3);
        let fx = h.feed(k);
        assert_eq!(h.e.mode(), Mode::Terminal);
        assert_eq!(fx.first(), Some(&Effect::EnterMode(Mode::Terminal)));
        assert!(fx.contains(&Effect::SnapToBottom));
    }
    let mut h = lines().normal_at(0, 0);
    h.feed("v");
    let fx = h.e.enter_terminal();
    assert!(fx.contains(&Effect::SetSelection(None)));
    assert!(fx.contains(&Effect::SnapToBottom));
}

// ---------------------------------------------------------------------------
// `0` disambiguation & counts
// ---------------------------------------------------------------------------

#[test]
fn zero_is_line_start_without_count() {
    let mut h = lines().normal_at(1, 8);
    h.feed("0");
    assert_eq!(h.cursor(), (1, 0));
}

#[test]
fn zero_appends_to_active_count() {
    let mut h = H::new(40, &["0123456789abcdefghijklmnopqrstuvwxyz"]).normal_at(0, 0);
    h.feed("10l");
    assert_eq!(h.cursor(), (0, 10));
    h.feed("20h");
    assert_eq!(h.cursor(), (0, 0));
}

#[test]
fn zero_after_operator_is_motion_or_count2() {
    let mut h = lines().normal_at(1, 8);
    h.feed("y0");
    assert_eq!(h.yank_text(), "one two ");
    assert_eq!(h.cursor(), (1, 0));
    // `y10l`: count2 = 10
    let mut h = H::new(40, &["0123456789abcdefghijklmnopqrstuvwxyz"]).normal_at(0, 0);
    h.feed("y10l");
    assert_eq!(h.yank_text(), "0123456789");
}

#[test]
fn counts_multiply() {
    let mut h = H::new(80, &["a b c d e f g h i j"]).normal_at(0, 0);
    h.feed("2y3w");
    assert_eq!(h.yank_text(), "a b c d e f ");
    h.feed("3w");
    assert_eq!(h.cursor(), (0, 6));
}

#[test]
fn huge_count_is_clamped() {
    let mut h = lines().normal_at(0, 0);
    h.feed("99999999999999999999");
    assert_eq!(h.e.showcmd(), MAX_COUNT.to_string());
    h.feed("j");
    assert_eq!(h.cursor(), (3, 0));
    // 100000 * 100000 multiplied is clamped too
    h.feed("gg100000y100000w");
    assert!(h.yanked().is_some());
}

#[test]
fn escape_cancels_pending() {
    let mut h = lines().normal_at(0, 0);
    h.feed("\"a3y");
    assert_eq!(h.e.showcmd(), "\"a3y");
    h.feed("<Esc>");
    assert_eq!(h.e.showcmd(), "");
    h.feed("w");
    assert_eq!(h.cursor(), (0, 6), "count discarded after <Esc>");
    assert!(h.yanked().is_none());
}

// ---------------------------------------------------------------------------
// Registers, doubled operators
// ---------------------------------------------------------------------------

#[test]
fn yy_is_linewise_with_trailing_newline() {
    let mut h = lines().normal_at(1, 4);
    h.feed("yy");
    assert_eq!(h.yanked(), Some(('+', "one two three four\n".into(), true)));
    assert_eq!(h.cursor(), (1, 4), "yy keeps the cursor");
}

#[test]
fn count_yy_and_report() {
    let mut h = lines().normal_at(0, 0);
    h.feed("3yy");
    assert_eq!(h.yank_text(), "alpha beta gamma\none two three four\n\n");
    assert!(h.has(&Effect::StatusMessage("3 lines yanked".into())));
    // count past the end is clamped
    h.feed("G5yy");
    assert_eq!(h.yank_text(), "last line here\n");
}

#[test]
fn register_prefix_positions() {
    for seq in ["\"a2yy", "2\"ayy"] {
        let mut h = lines().normal_at(0, 0);
        h.feed(seq);
        assert_eq!(
            h.yanked(),
            Some(('a', "alpha beta gamma\none two three four\n".into(), true)),
            "{seq}"
        );
        assert_eq!(h.e.registers().get('a').unwrap().text.lines().count(), 2);
    }
}

#[test]
fn uppercase_register_appends() {
    let mut h = lines().normal_at(0, 0);
    h.feed("\"ayw");
    assert_eq!(h.yanked(), Some(('a', "alpha ".into(), false)));
    h.feed("j\"Ayy");
    assert_eq!(
        h.yanked(),
        Some(('a', "alpha \none two three four\n".into(), true))
    );
}

#[test]
fn unnamed_register_without_clipboard() {
    let mut h = lines().normal_at(0, 0);
    h.e.options_mut().clipboard_unnamedplus = false;
    h.feed("yw");
    assert_eq!(h.yanked(), Some(('"', "alpha ".into(), false)));
    assert_eq!(h.e.registers().get('0').unwrap().text, "alpha ");
}

#[test]
fn black_hole_register_emits_no_yank() {
    let mut h = lines().normal_at(0, 0);
    h.feed("\"_yy");
    assert!(h.yanked().is_none());
}

#[test]
fn invalid_register_bells() {
    let mut h = lines().normal_at(0, 0);
    h.feed("\"!");
    assert!(h.bell());
}

#[test]
fn mutating_commands_bell_on_readonly_grid() {
    for k in ["d", "x", "p", "P", "c", "r", "u", "."] {
        let mut h = lines().normal_at(0, 0);
        h.feed(k);
        assert!(h.bell(), "{k} should bell");
        assert_eq!(h.e.mode(), Mode::Normal);
    }
}

#[test]
fn big_y_is_y_dollar() {
    let mut h = lines().normal_at(1, 4);
    h.feed("Y");
    assert_eq!(h.yanked(), Some(('+', "two three four".into(), false)));
}

#[test]
fn showcmd_tracks_pending_grammar() {
    let mut h = lines().normal_at(0, 0);
    h.feed("2\"a3y");
    assert_eq!(h.e.showcmd(), "2\"a3y");
    h.feed("4");
    assert_eq!(h.e.showcmd(), "2\"a3y4");
    h.feed("<Esc>g");
    assert_eq!(h.e.showcmd(), "g");
    h.feed("<Esc><C-w>");
    assert_eq!(h.e.showcmd(), "^W");
}

// ---------------------------------------------------------------------------
// Paste to prompt, pane commands
// ---------------------------------------------------------------------------

#[test]
fn gp_pastes_to_prompt_and_returns_to_terminal() {
    let mut h = lines().normal_at(1, 0);
    h.feed("yiw");
    let fx = h.feed("gp");
    assert!(fx.contains(&Effect::PasteToPrompt("one".into())));
    assert!(fx.contains(&Effect::SnapToBottom));
    assert_eq!(h.e.mode(), Mode::Terminal);
}

#[test]
fn g_big_p_pastes_and_stays_in_normal() {
    let mut h = lines().normal_at(1, 0);
    h.feed("\"byiw");
    h.feed("w");
    let fx = h.feed("\"b3gP");
    assert!(fx.contains(&Effect::PasteToPrompt("oneoneone".into())));
    assert_eq!(h.e.mode(), Mode::Normal);
}

#[test]
fn gp_with_empty_register_bells() {
    let mut h = lines().normal_at(0, 0);
    h.feed("\"zgp");
    assert!(h.bell());
    assert_eq!(h.e.mode(), Mode::Normal);
}

#[test]
fn ctrl_w_pane_commands() {
    let cases = [
        ("<C-w>h", PaneCmd::FocusLeft),
        ("<C-w>j", PaneCmd::FocusDown),
        ("<C-w>k", PaneCmd::FocusUp),
        ("<C-w>l", PaneCmd::FocusRight),
        ("<C-w><C-l>", PaneCmd::FocusRight),
        ("<C-w>s", PaneCmd::SplitHorizontal),
        ("<C-w>v", PaneCmd::SplitVertical),
        ("<C-w>c", PaneCmd::Close),
        ("<C-w>z", PaneCmd::Zoom),
        ("<C-w>=", PaneCmd::Equalize),
    ];
    for (seq, cmd) in cases {
        let mut h = lines().normal_at(0, 0);
        let fx = h.feed(seq);
        assert_eq!(fx, vec![Effect::PaneCommand(cmd)], "{seq}");
    }
    let mut h = lines().normal_at(0, 0);
    h.feed("<C-w>x");
    assert!(h.bell());
}

#[test]
fn ctrl_w_only_in_normal_mode() {
    let mut h = lines().normal_at(0, 0);
    h.feed("v<C-w>");
    assert!(h.bell());
    let mut h = lines().normal_at(0, 0);
    h.feed("y<C-w>");
    assert!(h.bell());
}

#[test]
fn command_line_basics() {
    let mut h = lines().normal_at(0, 0);
    h.feed(":");
    assert_eq!(h.e.mode(), Mode::CommandLine);
    h.feed("vsplit");
    assert_eq!(h.e.command_line(), Some("vsplit"));
    let fx = h.feed("<CR>");
    assert!(fx.contains(&Effect::ExCommand(vim::ExCmd::Vsplit)));
    assert_eq!(h.e.mode(), Mode::Normal);
    h.feed(":4<CR>");
    assert_eq!(h.cursor(), (3, 0));
    h.feed(":bogus<CR>");
    assert!(
        h.fx.iter()
            .any(|f| matches!(f, Effect::StatusMessage(m) if m.starts_with("E492")))
    );
    h.feed(":abc<Esc>");
    assert_eq!(h.e.mode(), Mode::Normal);
}

#[test]
fn hint_mode_escape() {
    let mut h = lines().normal_at(0, 0);
    h.e.enter_hint();
    assert_eq!(h.e.mode(), Mode::Hint);
    h.feed("x");
    assert!(h.bell());
    h.feed("<Esc>");
    assert_eq!(h.e.mode(), Mode::Normal);
}

#[test]
fn raw_shift_and_space_keys() {
    let mut h = lines().normal_at(0, 0);
    // Shift is ignored on characters: 'W' arrives already shifted.
    h.e.handle_key(
        VimKey::new(KeyCode::Char('W'), vim::KeyMod::SHIFT),
        &h.src,
        false,
    );
    assert_eq!(h.cursor(), (0, 6));
    h.e.handle_key(VimKey::plain(KeyCode::Space), &h.src, false);
    assert_eq!(h.cursor(), (0, 7));
}

#[test]
fn ex_commands_dispatch_once_and_reject_extra_arguments() {
    use vim::ExCmd::*;
    let mut h = H::new(60, &["text"]).normal_at(0, 0);
    for (cmd, action) in [
        ("sp", Split),
        ("split", Split),
        ("vs", Vsplit),
        ("vsp", Vsplit),
        ("vsplit", Vsplit),
        ("q", Quit),
        ("quit", Quit),
        ("close", Quit),
        ("clear", Clear),
        ("theme   gruvbox-dark", SetTheme("gruvbox-dark".into())),
        ("noh", NoHlSearch),
        ("nohlsearch", NoHlSearch),
    ] {
        let fx = h.feed(&format!(":{cmd}<CR>"));
        assert_eq!(
            fx.iter()
                .filter(|e| matches!(e, Effect::ExCommand(_) | Effect::PaneCommand(_)))
                .collect::<Vec<_>>(),
            [&Effect::ExCommand(action)]
        );
        assert_eq!(h.e.mode(), Mode::Normal);
    }
    for cmd in ["theme", "theme a b", "q now"] {
        assert!(
            h.feed(&format!(":{cmd}<CR>"))
                .iter()
                .any(|e| matches!(e, Effect::StatusMessage(_)))
        );
    }
}
