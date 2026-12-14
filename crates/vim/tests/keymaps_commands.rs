mod common;
use common::H;
use vim::{Effect, ExCmd, KeyCode, KeyMod, KeymapMatch, KeymapTrie, Mode, VimKey};

fn map(pairs: &[(&str, &str)]) -> KeymapTrie {
    KeymapTrie::from_string_map(
        &pairs
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect(),
    )
    .unwrap()
}
fn harness() -> H {
    H::new(40, &["abcdef"]).normal_at(0, 2)
}

#[test]
fn trie_longest_match_and_literal_fallback() {
    use KeymapMatch::*;
    let k = VimKey::char;
    let mut m = map(&[("a", "x"), ("abc", "y"), ("jk", "<Esc>")]);
    assert_eq!(m.feed(k('z')), None);
    assert_eq!(m.feed(k('a')), Pending);
    assert_eq!(m.feed(k('b')), Pending);
    assert_eq!(m.pending_keys(), &[k('a'), k('b')]);
    assert_eq!(m.flush_timeout(), vec![k('x'), k('b')]);
    assert_eq!(m.feed(k('a')), Pending);
    assert_eq!(m.feed(k('b')), Pending);
    assert_eq!(m.feed(k('c')), Matched(vec![k('y')]));
    assert_eq!(m.feed(k('j')), Pending);
    assert_eq!(m.feed(k('z')), Matched(vec![k('j'), k('z')]));
    m.insert(&[k('a')], vec![]);
    assert_eq!(m.feed(k('a')), Pending);
    assert!(m.flush_timeout().is_empty());
    m.feed(k('j'));
    m.clear();
    assert!(m.is_empty() && m.pending_keys().is_empty());
}

#[test]
fn remap_modes_and_nonrecursive_expansion() {
    let mut h = harness();
    h.e.set_keymaps(
        map(&[
            ("H", "^"),
            ("L", "$"),
            ("h", "l"),
            ("l", "h"),
            ("<leader>y", "yy"),
        ]),
        map(&[("H", "$")]),
    );
    h.e.handle_key(
        VimKey::new(KeyCode::Char('H'), KeyMod::SHIFT),
        &h.src,
        false,
    );
    assert_eq!(h.cursor(), (0, 0));
    h.feed("h");
    assert_eq!(h.cursor(), (0, 1));
    h.feed("L");
    assert_eq!(h.cursor(), (0, 5));
    h.feed("H<Space>y");
    assert!(h.yanked().is_some());
    for visual in ["v", "V", "<C-v>"] {
        h.feed("H");
        h.feed(visual);
        h.feed("H");
        assert_eq!(h.cursor(), (0, 5));
        h.feed("<Esc>");
    }
    h.feed(":H");
    assert_eq!(h.e.command_line(), Some("H"));
    h.e.enter_terminal();
    assert_eq!(h.feed("H"), [Effect::PassThrough(VimKey::char('H'))]);
}

#[test]
fn timeout_and_redispatch() {
    let mut h = harness();
    h.e.set_keymaps(
        map(&[("z", "$"), ("zz", "0"), ("X", "0"), ("ll", "$")]),
        map(&[]),
    );
    assert!(h.feed("z").is_empty());
    assert_eq!(h.cursor(), (0, 2));
    assert!(h.e.has_pending_keymap());
    assert!(!h.e.flush_timeout().is_empty());
    assert!(!h.e.has_pending_keymap());
    assert_eq!(h.cursor(), (0, 5));
    assert!(h.e.flush_timeout().is_empty());
    h.feed("zX");
    assert_eq!(h.cursor(), (0, 0));
    h.feed("l");
    h.e.flush_timeout();
    assert_eq!(h.cursor(), (0, 1));
    h.feed("zz");
    assert_eq!(h.cursor(), (0, 0));
    h.feed("z");
    h.e.enter_terminal();
    assert!(h.e.flush_timeout().is_empty());
    assert_eq!(h.e.mode(), Mode::Terminal);
}

#[test]
fn history_deduplicates_and_preserves_draft() {
    let mut h = harness();
    h.feed(":split<CR>:quit<CR>:split<CR>:draft<Up>");
    assert_eq!(h.e.command_line(), Some("split"));
    h.feed("<C-p><Up>");
    assert_eq!(h.e.command_line(), Some("quit"));
    h.feed("<C-n><Down><Down>");
    assert_eq!(h.e.command_line(), Some("draft"));
    h.feed("<Esc>");
    for n in 0..205 {
        h.feed(&format!(":{n}<CR>"));
    }
    h.feed(":");
    for _ in 0..205 {
        h.feed("<Up>");
    }
    assert_eq!(h.e.command_line(), Some("5"));
}

#[test]
fn wildmenu_cycles_and_clears() {
    let mut h = harness();
    h.feed(":tab<Tab>");
    assert_eq!(
        h.e.command_completions(),
        ["tabnew", "tabnext", "tabprev", "tabclose"]
    );
    assert_eq!(h.e.command_completion_index(), Some(0));
    h.feed("<S-Tab>");
    assert_eq!(h.e.command_line(), Some("tabclose"));
    h.feed("<Tab><Tab>");
    assert_eq!(h.e.command_line(), Some("tabnext"));
    h.feed("<BS>");
    assert!(h.e.command_completions().is_empty());
    h.feed("<C-u>theme <S-Tab>");
    assert_eq!(h.e.command_line(), Some("theme light"));
    assert_eq!(h.e.command_completion_index(), Some(4));
    h.feed("<C-u>set f<Tab>");
    assert_eq!(h.e.command_line(), Some("set fontsize="));
    h.feed("1");
    assert_eq!(h.e.command_completion_index(), None);
    h.feed("<C-u>abc<Tab>");
    assert_eq!(h.e.command_line(), Some("abc"));
    h.feed("<C-u><Tab><Esc>");
    assert!(h.e.command_completions().is_empty());
    assert_eq!(h.e.command_completion_index(), None);
}

#[test]
fn ex_commands_and_aliases() {
    let mut h = harness();
    for (cmd, action) in [
        (
            "set wrapscan",
            ExCmd::SetOption {
                key: "wrapscan".into(),
                value: None,
            },
        ),
        (
            "set fontsize=13",
            ExCmd::SetOption {
                key: "fontsize".into(),
                value: Some("13".into()),
            },
        ),
        ("save-session", ExCmd::SaveSession("default".into())),
        ("mksession work", ExCmd::SaveSession("work".into())),
        ("load-session dev", ExCmd::LoadSession("dev".into())),
        ("source-session", ExCmd::LoadSession("default".into())),
        ("write my file", ExCmd::WriteFile("my file".into())),
    ] {
        assert!(
            h.feed(&format!(":{cmd}<CR>"))
                .contains(&Effect::ExCommand(action))
        );
    }
}
